// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! wayvnc-based remote-view provider (Linux VNC diagnostic fallback).
//!
//! Per the Computer-Use spec §"Diagnostic Fallback: VNC + noVNC", wayvnc
//! attaches to the agent's wlroots (sway) compositor via the wlr-screencopy
//! protocol and exposes it over VNC. When a browser-based client is requested,
//! a noVNC/websockify proxy is started so the session can be viewed from any
//! browser without installing a VNC client.
//!
//! This implements the provider-neutral [`RemoteViewOperations`] contract so
//! `ah desktop remote-view --provider wayvnc` selects it without any change to
//! higher layers. It manages real `wayvnc` and `novnc_proxy` child processes.
//!
//! Config-field interpretation for this provider (the contract is shared with
//! RustDesk, whose fields are relay-oriented):
//! - `server_endpoint` — the `host:port` the VNC server binds to (e.g.
//!   `0.0.0.0:5900`).
//! - `access_token` — optional VNC password.
//! - `web_client_url` — when set, the `host:port` at which to serve the noVNC
//!   browser client (e.g. `0.0.0.0:6080`); the resolved browser URL is logged.
//!
//! Either endpoint may instead be `unix:<path>` (both or neither): `wayvnc`
//! then listens on that Unix-domain socket and `websockify` serves the noVNC
//! client and bridges to it on the other. An approval request's surface is
//! hosted this way, in an owner-only directory, so no loopback port reaches
//! its page (APR-AREQ6 of `specs/Interactive-Login-Requests.md`).
//!
//! The Wayland display to attach to is taken from `WAYLAND_DISPLAY` in the
//! environment (the active desktop session's nested compositor).

use ah_domain_types::remote_view::*;
use ah_proc_contain::ReapOnDrop;
use std::process::{Command, Stdio};

/// Detach a child into its own session so it survives the CLI process exit
/// (the remote-view host must keep running for the login request's lifetime,
/// after the `ah desktop login-session` call that spawned it returns).
#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid() is async-signal-safe and the only call made in the
    // forked child before exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn detach(_cmd: &mut Command) {}

/// Default VNC port when `server_endpoint` omits one.
const DEFAULT_VNC_PORT: u16 = 5900;
/// Default noVNC HTTP port when `web_client_url` omits one.
const DEFAULT_NOVNC_PORT: u16 = 6080;

/// Test seam: when `AH_REMOTE_VIEW_DRY_RUN` is set, `start` validates and
/// records the intended commands but does not spawn real processes. This keeps
/// unit tests hermetic (no compositor / no listening sockets) while exercising
/// the real config resolution and state machine.
fn dry_run() -> bool {
    std::env::var_os("AH_REMOTE_VIEW_DRY_RUN").is_some()
}

/// Parse a `host:port` string, falling back to `default_port` when the port is
/// absent and to `127.0.0.1` when the host is empty. A bare `:PORT` binds all
/// interfaces only if explicitly given as `0.0.0.0:PORT`.
pub(crate) fn parse_host_port(s: &str, default_port: u16) -> (String, u16) {
    match s.rsplit_once(':') {
        Some((host, port)) => {
            let host = if host.is_empty() { "127.0.0.1" } else { host };
            let port = port.parse().unwrap_or(default_port);
            (host.to_string(), port)
        }
        None => {
            let host = if s.is_empty() { "127.0.0.1" } else { s };
            (host.to_string(), default_port)
        }
    }
}

/// Build the `wayvnc` argument vector (pure; testable).
///
/// `wayvnc -S <control_socket> [--render-cursor] <host> <port>` binds the VNC
/// server to `host:port` and captures the compositor named by
/// `WAYLAND_DISPLAY`.
///
/// The explicit `-S`/`--socket` control-socket path is critical for concurrent
/// and repeated login sessions: wayvnc's default control socket lives at a
/// single per-`XDG_RUNTIME_DIR` location (`$XDG_RUNTIME_DIR/wayvnc/ctl`). Every
/// nested-compositor login session on a host shares the same `XDG_RUNTIME_DIR`,
/// so with the default path a single still-running (or leaked) wayvnc makes
/// every subsequent `wayvnc` abort at startup with "Another wayvnc process is
/// already running" — it never binds the VNC port, and the caller sees
/// "wayvnc did not start listening ... it likely failed to attach to the
/// Wayland compositor". Giving each host its own control socket removes that
/// cross-session collision.
pub(crate) fn wayvnc_args(control_socket: &str, host: &str, port: u16) -> Vec<String> {
    vec![
        "--socket".to_string(),
        control_socket.to_string(),
        "--render-cursor".to_string(),
        host.to_string(),
        port.to_string(),
    ]
}

/// Build the `wayvnc` argument vector for a VNC server on the Unix-domain
/// socket `socket` (pure; testable): `--unix-socket` makes the address
/// argument a socket path (wayvnc 0.6 and later, `wayvnc --help`). An approval
/// request's surface listens only on such a socket, in an owner-only
/// directory (APR-AREQ6 of `specs/Interactive-Login-Requests.md`).
pub(crate) fn wayvnc_unix_args(control_socket: &str, socket: &std::path::Path) -> Vec<String> {
    vec![
        "--socket".to_string(),
        control_socket.to_string(),
        "--render-cursor".to_string(),
        "--unix-socket".to_string(),
        socket.display().to_string(),
    ]
}

/// Build the `websockify` argument vector that serves the noVNC client from
/// `web_root` and bridges its WebSocket to the VNC server, listening on the
/// Unix-domain socket `listen` (owner-only, `0600`) and connecting to the VNC
/// server's socket `target` (pure; testable). The `novnc` launcher has no
/// Unix-socket options, so `websockify` is run directly
/// (<https://github.com/novnc/websockify>, `--unix-listen` / `--unix-target`).
pub(crate) fn websockify_unix_args(
    web_root: &std::path::Path,
    listen: &std::path::Path,
    target: &std::path::Path,
) -> Vec<String> {
    vec![
        "--web".to_string(),
        web_root.display().to_string(),
        format!("--unix-listen={}", listen.display()),
        "--unix-listen-mode=600".to_string(),
        format!("--unix-target={}", target.display()),
    ]
}

/// The directory of the noVNC web client (`vnc.html` and its modules):
/// `AH_NOVNC_WEB_ROOT` when set, otherwise beside the `novnc` launcher on
/// `PATH` (`<prefix>/share/webapps/novnc` in Nix's package,
/// `<prefix>/share/novnc` elsewhere), otherwise the distributions' locations.
fn novnc_web_root() -> Option<std::path::PathBuf> {
    let has_client = |dir: &std::path::Path| dir.join("vnc.html").is_file();
    if let Some(dir) = std::env::var_os("AH_NOVNC_WEB_ROOT") {
        let dir = std::path::PathBuf::from(dir);
        return has_client(&dir).then_some(dir);
    }
    let beside_launcher = ["novnc", "novnc_proxy"]
        .into_iter()
        .filter_map(|name| which::which(name).ok())
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .filter_map(|path| Some(path.parent()?.parent()?.to_path_buf()))
        .flat_map(|prefix| {
            [
                prefix.join("share/webapps/novnc"),
                prefix.join("share/novnc"),
            ]
        });
    let system = ["/usr/share/novnc", "/usr/share/webapps/novnc"].map(std::path::PathBuf::from);
    beside_launcher.chain(system).find(|dir| has_client(dir))
}

/// Poll until the Unix-domain socket `socket` accepts a connection (wayvnc is
/// serving), with the budget of [`wait_for_listener`].
fn wait_for_unix_listener(socket: &std::path::Path) -> bool {
    let total_ms: u64 = std::env::var("AH_WAYVNC_LISTEN_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(8000);
    for _ in 0..(total_ms / 100).max(1) {
        #[cfg(unix)]
        if std::os::unix::net::UnixStream::connect(socket).is_ok() {
            return true;
        }
        #[cfg(not(unix))]
        let _ = socket;
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Per-host wayvnc control-socket path.
///
/// Derived from the host id (which already embeds the profile name and the
/// launching process id, so it is unique per login session) and placed under
/// the session's runtime dir when available, falling back to `/tmp`. The host
/// id is sanitized so it is always a single safe path segment.
pub(crate) fn wayvnc_control_socket_path(runtime_dir: &str, host_id: &str) -> String {
    let sanitized: String = host_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = if runtime_dir.is_empty() {
        "/tmp"
    } else {
        runtime_dir
    };
    format!("{dir}/wayvnc-{sanitized}.ctl")
}

/// Build the `novnc_proxy` argument vector (pure; testable).
///
/// `novnc_proxy --vnc <vnc_host>:<vnc_port> --listen <novnc_host>:<novnc_port>`
/// serves the noVNC web client and bridges WebSocket → VNC via websockify.
pub(crate) fn novnc_args(
    vnc_host: &str,
    vnc_port: u16,
    novnc_host: &str,
    novnc_port: u16,
) -> Vec<String> {
    vec![
        "--vnc".to_string(),
        format!("{vnc_host}:{vnc_port}"),
        "--listen".to_string(),
        format!("{novnc_host}:{novnc_port}"),
    ]
}

/// Return `requested` if it can be bound on `host`, otherwise an OS-chosen free
/// port. On a host running VMs the default VNC port (5900) is almost always
/// taken by a libvirt/QEMU console; binding wayvnc there fails and would leave
/// the noVNC client pointed at the VM's screen, so we must use a free port.
pub(crate) fn pick_free_vnc_port(host: &str, requested: u16) -> u16 {
    use std::net::TcpListener;
    if TcpListener::bind((host, requested)).is_ok() {
        return requested;
    }
    TcpListener::bind((host, 0))
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(requested)
}

/// Poll until `host:port` accepts a TCP connection (wayvnc is serving).
///
/// Budget defaults to ~8 seconds (was 3s) because wayvnc's compositor attach +
/// listen can legitimately take several seconds on a heavily-loaded host, and a
/// too-short deadline reports a spurious "failed to attach". Override with
/// `AH_WAYVNC_LISTEN_TIMEOUT_MS`. Returns false if the listener never came up.
fn wait_for_listener(host: &str, port: u16) -> bool {
    let total_ms: u64 = std::env::var("AH_WAYVNC_LISTEN_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(8000);
    let attempts = (total_ms / 100).max(1);
    for _ in 0..attempts {
        if std::net::TcpStream::connect((host, port)).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Per-host wayvnc log file path (sibling to its control socket under the
/// runtime dir). Captures wayvnc's stdout+stderr so a failed compositor attach
/// is diagnosable. Falls back to the system temp dir when no runtime dir.
fn wayvnc_log_path(runtime_dir: &str, host_id: &str) -> String {
    let base = if runtime_dir.is_empty() {
        std::env::temp_dir()
    } else {
        std::path::PathBuf::from(runtime_dir)
    };
    // Sanitize the host id into a single safe path segment (no external dep on
    // the sibling provider's helper).
    let safe: String = host_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    base.join(format!("wayvnc-{safe}.log")).to_string_lossy().into_owned()
}

/// wayvnc remote-view provider managing real `wayvnc` + `novnc_proxy` children.
pub struct WayvncProvider {
    config: Option<RemoteViewConfig>,
    state: RemoteViewConnectionState,
    /// A reap-on-drop handle: once `session_remote_view::start_surface` lets
    /// the provider go, the host is reaped when a pid-only teardown ends it
    /// (`specs/Auto-Daemonization.md` § "Reaping what a long-lived process
    /// spawns"). [`RemoteViewOperations::stop`] still reaps it through the
    /// handle.
    wayvnc: Option<ReapOnDrop>,
    /// The noVNC proxy, held like `wayvnc`.
    novnc: Option<ReapOnDrop>,
    /// PID of the `wayvnc` host process (the primary remote-view host).
    host_pid: Option<u32>,
    /// Per-host wayvnc control-socket path to clean up on stop.
    control_socket: Option<String>,
    /// The Unix sockets the VNC server and the noVNC bridge listen on, removed
    /// on stop.
    listen_sockets: Vec<std::path::PathBuf>,
    wayland_display_override: Option<String>,
    xdg_runtime_dir_override: Option<String>,
}

impl WayvncProvider {
    pub fn new() -> Self {
        Self {
            config: None,
            state: RemoteViewConnectionState::Disconnected,
            wayvnc: None,
            novnc: None,
            host_pid: None,
            control_socket: None,
            listen_sockets: Vec::new(),
            wayland_display_override: None,
            xdg_runtime_dir_override: None,
        }
    }

    pub fn with_session_env(
        mut self,
        wayland_display: impl Into<String>,
        xdg_runtime_dir: Option<String>,
    ) -> Self {
        self.wayland_display_override = Some(wayland_display.into());
        self.xdg_runtime_dir_override = xdg_runtime_dir;
        self
    }

    /// Resolve the Wayland display of the session to attach to.
    fn wayland_display(&self) -> Result<String, String> {
        if let Some(display) = &self.wayland_display_override {
            return Ok(display.clone());
        }

        std::env::var("WAYLAND_DISPLAY").map_err(|_| {
            "WAYLAND_DISPLAY is not set; wayvnc requires a running wlroots (sway) \
             compositor session. Start a desktop session first."
                .to_string()
        })
    }

    fn xdg_runtime_dir(&self) -> Option<String> {
        self.xdg_runtime_dir_override
            .clone()
            .or_else(|| std::env::var("XDG_RUNTIME_DIR").ok())
    }
}

impl Default for WayvncProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteViewOperations for WayvncProvider {
    fn start(&mut self, config: &RemoteViewConfig) -> Result<RemoteViewStatus, String> {
        if self.state == RemoteViewConnectionState::Connected {
            return Err("provider is already started".to_string());
        }

        let (vnc_host, requested_port) = parse_host_port(&config.server_endpoint, DEFAULT_VNC_PORT);
        // A VNC server on a Unix socket (an approval surface's, APR-AREQ6) is
        // bridged only to a Unix socket: a TCP bridge in front of it would be
        // the loopback port the socket exists to avoid.
        let vnc_socket =
            ah_domain_types::login_surface::unix_endpoint_path(&config.server_endpoint)
                .map(std::path::Path::to_path_buf);
        let web_socket = config
            .web_client_url
            .as_deref()
            .and_then(ah_domain_types::login_surface::unix_endpoint_path)
            .map(std::path::Path::to_path_buf);
        if let Some(web) = &config.web_client_url {
            if web_socket.is_some() != vnc_socket.is_some() {
                return Err(format!(
                    "the VNC server ({}) and the noVNC bridge ({web}) must both listen on Unix \
                     sockets or both on TCP ports",
                    config.server_endpoint
                ));
            }
        }

        if dry_run() {
            // Validate resolution without spawning. Record state as if running.
            self.config = Some(config.clone());
            self.state = RemoteViewConnectionState::Connected;
            self.host_pid = Some(0);
            return Ok(self.status());
        }

        let display = self.wayland_display()?;
        let runtime_dir = self.xdg_runtime_dir().unwrap_or_default();

        // Use a free VNC port (the default 5900 is usually taken by a VM
        // console on hosts running libvirt/QEMU). Unused on a Unix socket.
        let vnc_port = if vnc_socket.is_some() {
            requested_port
        } else {
            pick_free_vnc_port(&vnc_host, requested_port)
        };
        let vnc_endpoint = match &vnc_socket {
            Some(socket) => socket.display().to_string(),
            None => format!("{vnc_host}:{vnc_port}"),
        };
        // Give this host its own control socket so a still-running or leaked
        // wayvnc from another session on the same XDG_RUNTIME_DIR cannot block
        // startup (see `wayvnc_args`). Remove any stale file at that path first
        // so a crashed predecessor with the same id cannot leave us wedged.
        let control_socket = wayvnc_control_socket_path(&runtime_dir, &config.host_id);
        let _ = std::fs::remove_file(&control_socket);
        self.control_socket = Some(control_socket.clone());
        let wl_args = match &vnc_socket {
            Some(socket) => {
                // A stale socket of an earlier surface would make wayvnc fail to bind.
                let _ = std::fs::remove_file(socket);
                self.listen_sockets.push(socket.clone());
                wayvnc_unix_args(&control_socket, socket)
            }
            None => wayvnc_args(&control_socket, &vnc_host, vnc_port),
        };

        // Launch wayvnc attached to the session compositor. Capture its
        // stdout+stderr to a per-host log file rather than discarding them: when
        // wayvnc fails to attach (no outputs, unsupported screencopy, a crash,
        // or just slow startup under load), its own message is the only way to
        // know *why*, and the failure path below reads this log back into the
        // returned error. See `wayvnc_log_path`.
        let log_path = wayvnc_log_path(&runtime_dir, &config.host_id);
        let _ = std::fs::remove_file(&log_path);
        let log_file = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).ok();
        let mut cmd = Command::new("wayvnc");
        cmd.args(&wl_args).env("WAYLAND_DISPLAY", &display).stdin(Stdio::null());
        match log_file.as_ref().and_then(|f| f.try_clone().ok().zip(f.try_clone().ok())) {
            Some((out, err)) => {
                cmd.stdout(Stdio::from(out)).stderr(Stdio::from(err));
            }
            None => {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
        if !runtime_dir.is_empty() {
            cmd.env("XDG_RUNTIME_DIR", &runtime_dir);
        }
        detach(&mut cmd);
        let wayvnc_child = cmd
            .spawn()
            .map_err(|e| format!("failed to launch wayvnc (is it installed?): {e}"))?;
        self.host_pid = Some(wayvnc_child.id());
        self.wayvnc = Some(ReapOnDrop::new(wayvnc_child));

        // Verify wayvnc actually came up on the VNC port. If it died (e.g. it
        // could not attach to the compositor), fail loudly rather than leave a
        // noVNC client pointed at nothing — or, worse, at another VNC server.
        let listening = match &vnc_socket {
            Some(socket) => wait_for_unix_listener(socket),
            None => wait_for_listener(&vnc_host, vnc_port),
        };
        if !listening {
            if let Some(mut c) = self.wayvnc.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            self.host_pid = None;
            if let Some(path) = self.control_socket.take() {
                let _ = std::fs::remove_file(&path);
            }
            // Surface wayvnc's own last words so the failure is diagnosable
            // instead of a bare inference. Keeps the log on disk for inspection.
            let detail = std::fs::read_to_string(&log_path)
                .ok()
                .map(|s| {
                    let mut lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
                    let tail = lines.split_off(lines.len().saturating_sub(12));
                    tail.join(" | ")
                })
                .filter(|s| !s.is_empty())
                .map(|t| format!("; wayvnc said: {t}"))
                .unwrap_or_default();
            return Err(format!(
                "wayvnc did not start listening on {vnc_endpoint}; \
                 it likely failed to attach to the Wayland compositor{detail} \
                 (full log: {})",
                log_path
            ));
        }

        // Optionally serve the noVNC browser client.
        if let Some(web) = &config.web_client_url {
            let mut nv_cmd = match (&web_socket, &vnc_socket) {
                (Some(listen), Some(target)) => {
                    let Some(web_root) = novnc_web_root() else {
                        if let Some(mut c) = self.wayvnc.take() {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                        self.host_pid = None;
                        if let Some(path) = self.control_socket.take() {
                            let _ = std::fs::remove_file(&path);
                        }
                        return Err(
                            "cannot find the noVNC web client (vnc.html); install noVNC or set \
                             AH_NOVNC_WEB_ROOT"
                                .to_string(),
                        );
                    };
                    let _ = std::fs::remove_file(listen);
                    self.listen_sockets.push(listen.clone());
                    let mut cmd = Command::new("websockify");
                    cmd.args(websockify_unix_args(&web_root, listen, target));
                    cmd
                }
                _ => {
                    let (novnc_host, novnc_port) = parse_host_port(web, DEFAULT_NOVNC_PORT);
                    let mut cmd = Command::new("novnc");
                    cmd.args(novnc_args(&vnc_host, vnc_port, &novnc_host, novnc_port));
                    cmd
                }
            };
            nv_cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            detach(&mut nv_cmd);
            match nv_cmd.spawn() {
                Ok(child) => self.novnc = Some(ReapOnDrop::new(child)),
                Err(e) => {
                    // Roll back the wayvnc child so we don't leak it.
                    if let Some(mut c) = self.wayvnc.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    self.host_pid = None;
                    if let Some(path) = self.control_socket.take() {
                        let _ = std::fs::remove_file(&path);
                    }
                    return Err(format!("failed to launch noVNC proxy: {e}"));
                }
            }
        }

        self.config = Some(config.clone());
        self.state = RemoteViewConnectionState::Connected;
        Ok(self.status())
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.state == RemoteViewConnectionState::Disconnected {
            return Err("provider is not running".to_string());
        }
        for child in [self.novnc.take(), self.wayvnc.take()].into_iter().flatten() {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
        }
        self.state = RemoteViewConnectionState::Disconnected;
        self.host_pid = None;
        self.config = None;
        if let Some(path) = self.control_socket.take() {
            let _ = std::fs::remove_file(&path);
        }
        for socket in self.listen_sockets.drain(..) {
            let _ = std::fs::remove_file(socket);
        }
        Ok(())
    }

    fn status(&self) -> RemoteViewStatus {
        RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: self.state.clone(),
            // wayvnc does not report viewer counts through this interface yet.
            viewer_count: 0,
            host_pid: self.host_pid,
        }
    }

    fn pids(&self) -> Vec<u32> {
        // Both the wayvnc host and the noVNC proxy (if any) must be terminated
        // on stop, so report both for the CLI to persist.
        let mut pids = Vec::new();
        if let Some(c) = &self.wayvnc {
            pids.push(c.id());
        }
        if let Some(c) = &self.novnc {
            pids.push(c.id());
        }
        if pids.is_empty() {
            if let Some(p) = self.host_pid {
                pids.push(p);
            }
        }
        pids
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(server: &str, web: Option<&str>) -> RemoteViewConfig {
        RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: server.to_string(),
            host_id: "session-1".to_string(),
            access_token: None,
            web_client_url: web.map(|s| s.to_string()),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_host_port_defaults_and_explicit() {
        assert_eq!(
            parse_host_port("0.0.0.0:5900", 5900),
            ("0.0.0.0".into(), 5900)
        );
        assert_eq!(
            parse_host_port("127.0.0.1", 5900),
            ("127.0.0.1".into(), 5900)
        );
        assert_eq!(parse_host_port("", 5900), ("127.0.0.1".into(), 5900));
        assert_eq!(parse_host_port("host:bogus", 5900), ("host".into(), 5900));
        assert_eq!(
            parse_host_port("0.0.0.0:6080", 6080),
            ("0.0.0.0".into(), 6080)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn wayvnc_args_bind_host_and_port() {
        assert_eq!(
            wayvnc_args("/run/user/1000/wayvnc-x.ctl", "0.0.0.0", 5900),
            vec![
                "--socket",
                "/run/user/1000/wayvnc-x.ctl",
                "--render-cursor",
                "0.0.0.0",
                "5900"
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn control_socket_path_is_unique_per_host_and_sanitized() {
        // Distinct host ids (which embed the launching pid) yield distinct paths
        // so concurrent sessions never share a control socket.
        let a = wayvnc_control_socket_path("/run/user/1000", "login-default-111");
        let b = wayvnc_control_socket_path("/run/user/1000", "login-default-222");
        assert_ne!(a, b);
        assert_eq!(a, "/run/user/1000/wayvnc-login-default-111.ctl");

        // Unsafe characters are collapsed to a single safe path segment.
        let sanitized = wayvnc_control_socket_path("/run/user/1000", "login/../evil id");
        assert_eq!(sanitized, "/run/user/1000/wayvnc-login____evil_id.ctl");

        // Empty runtime dir falls back to /tmp.
        assert_eq!(
            wayvnc_control_socket_path("", "host-1"),
            "/tmp/wayvnc-host-1.ctl"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn novnc_args_bridge_vnc_to_listen() {
        assert_eq!(
            novnc_args("127.0.0.1", 5900, "0.0.0.0", 6080),
            vec!["--vnc", "127.0.0.1:5900", "--listen", "0.0.0.0:6080"]
        );
    }

    /// APR-AREQ6: an approval surface's VNC server and noVNC bridge listen on
    /// Unix sockets, never on a TCP port.
    #[test]
    #[serial_test::parallel(env)]
    fn unix_socket_args_name_sockets_and_no_port() {
        let vnc = std::path::Path::new("/run/user/1000/ah-approval-surfaces/7/vnc.sock");
        let novnc = std::path::Path::new("/run/user/1000/ah-approval-surfaces/7/novnc.sock");
        assert_eq!(
            wayvnc_unix_args("/run/user/1000/wayvnc-x.ctl", vnc),
            vec![
                "--socket",
                "/run/user/1000/wayvnc-x.ctl",
                "--render-cursor",
                "--unix-socket",
                "/run/user/1000/ah-approval-surfaces/7/vnc.sock",
            ]
        );
        assert_eq!(
            websockify_unix_args(std::path::Path::new("/share/novnc"), novnc, vnc),
            vec![
                "--web",
                "/share/novnc",
                "--unix-listen=/run/user/1000/ah-approval-surfaces/7/novnc.sock",
                "--unix-listen-mode=600",
                "--unix-target=/run/user/1000/ah-approval-surfaces/7/vnc.sock",
            ]
        );
    }

    /// A VNC server on a Unix socket is never bridged to a TCP port (that port
    /// would be the way around the socket), nor the other way round. Refused
    /// before anything is started.
    #[test]
    #[serial_test::parallel(env)]
    fn a_unix_socket_vnc_server_is_bridged_only_to_a_unix_socket() {
        for (vnc, web) in [
            ("unix:/run/user/1/s/vnc.sock", "127.0.0.1:6080"),
            ("127.0.0.1:5900", "unix:/run/user/1/s/novnc.sock"),
        ] {
            let mut provider = WayvncProvider::new();
            let error = provider.start(&cfg(vnc, Some(web))).expect_err("mixed endpoints");
            assert!(error.contains("both listen on Unix sockets"), "{error}");
            assert_eq!(
                provider.status().state,
                RemoteViewConnectionState::Disconnected
            );
            assert!(provider.pids().is_empty());
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn pick_free_vnc_port_avoids_taken_port() {
        // A port held open by a listener (mimicking a VM's VNC console) must not
        // be chosen; the picker returns a different, free port instead.
        let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let taken = held.local_addr().unwrap().port();
        let chosen = pick_free_vnc_port("127.0.0.1", taken);
        assert_ne!(chosen, taken, "should not pick the in-use port");
        assert_ne!(chosen, 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn new_provider_is_disconnected_with_wayvnc_identity() {
        let p = WayvncProvider::new();
        let s = p.status();
        assert_eq!(s.provider, RemoteViewProvider::Wayvnc);
        assert_eq!(s.state, RemoteViewConnectionState::Disconnected);
        assert_eq!(s.host_pid, None);
    }

    #[test]
    #[serial_test::serial(env)]
    fn dry_run_start_stop_cycle() {
        let _env = crate::test_env::EnvSnapshot::take();
        // SAFETY: single-threaded test; sets a process-scoped env var.
        unsafe { std::env::set_var("AH_REMOTE_VIEW_DRY_RUN", "1") };
        let mut p = WayvncProvider::new();
        let status = p.start(&cfg("0.0.0.0:5900", Some("0.0.0.0:6080"))).unwrap();
        assert_eq!(status.state, RemoteViewConnectionState::Connected);
        assert_eq!(status.provider, RemoteViewProvider::Wayvnc);
        // Double start rejected.
        assert!(p.start(&cfg("0.0.0.0:5900", None)).is_err());
        p.stop().unwrap();
        assert_eq!(p.status().state, RemoteViewConnectionState::Disconnected);
        // Stop when not running rejected.
        assert!(p.stop().is_err());
        unsafe { std::env::remove_var("AH_REMOTE_VIEW_DRY_RUN") };
    }
}
