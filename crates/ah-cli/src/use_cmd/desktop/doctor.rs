// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop doctor` — probe the host for desktop-automation capabilities
//! and report them in the provisional capability schema keyed by
//! `{host, executionMode, feature}`.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

#[cfg(target_os = "linux")]
use super::session;
#[cfg(target_os = "linux")]
use ah_automation_sessions::{EntityKind, Registry};
use anyhow::Result;
use clap::Args;
use serde::Serialize;
#[cfg(target_os = "linux")]
use std::net::ToSocketAddrs;
#[cfg(target_os = "linux")]
use std::process::Command;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

#[derive(Args, Clone, Debug)]
pub struct DoctorArgs {
    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Ask the OS to prompt for any missing automation permission.
    ///
    /// On macOS this raises the system Accessibility dialog. It is opt-in
    /// because a probe that blocks on a modal is useless in CI or in a
    /// background agent run — the default reports the missing grant instead.
    #[arg(long)]
    pub request_permissions: bool,
}

// ---------------------------------------------------------------------------
// Capability schema types
// ---------------------------------------------------------------------------

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityReport {
    pub host: String,
    pub execution_mode: String,
    /// The desktop substrate that answered: `native` or `guiassert`
    /// (specs/Computer-Use/Computer-Use.md § "Capability Discovery"), so a
    /// caller can tell which implementation the platform default selected.
    pub substrate: &'static str,
    pub capabilities: Vec<CapabilityEntry>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityEntry {
    pub feature: String,
    pub state: CapabilityState,
    pub requires: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityState {
    Supported,
    Available,
    Degraded,
    Unavailable,
}

impl std::fmt::Display for CapabilityState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Supported => write!(f, "supported"),
            Self::Available => write!(f, "available"),
            Self::Degraded => write!(f, "degraded"),
            Self::Unavailable => write!(f, "unavailable"),
        }
    }
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

/// Check whether a binary is reachable on `$PATH`.
#[cfg(target_os = "linux")]
fn has_binary(name: &str) -> bool {
    which::which(name).is_ok()
}

#[cfg(target_os = "linux")]
fn ffmpeg_supports_input_format(format: &str) -> bool {
    let output = match Command::new("ffmpeg").args(["-hide_banner", "-formats"]).output() {
        Ok(output) => output,
        Err(_) => return false,
    };
    let mut formats = String::from_utf8_lossy(&output.stdout).into_owned();
    formats.push_str(&String::from_utf8_lossy(&output.stderr));
    ffmpeg_formats_contain_input(&formats, format)
}

#[cfg(target_os = "linux")]
fn ffmpeg_formats_contain_input(formats: &str, format: &str) -> bool {
    formats.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let Some(flags) = fields.next() else {
            return false;
        };
        flags.contains('D') && fields.any(|field| field == format)
    })
}

#[cfg(target_os = "linux")]
fn appium_has_linux_driver() -> bool {
    let output = match Command::new("appium")
        .args(["driver", "list", "--installed", "--json"])
        .output()
    {
        Ok(output) => output,
        Err(_) => return false,
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    appium_driver_list_has_linux_driver(&stdout)
}

#[cfg(target_os = "linux")]
fn appium_driver_list_has_linux_driver(json: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    value.as_object().is_some_and(|drivers| drivers.contains_key("linux"))
}

#[cfg(target_os = "linux")]
fn has_linux_desktop_webdriver_runtime() -> bool {
    has_binary("selenium-webdriver-at-spi-run") || appium_has_linux_driver()
}

#[cfg(target_os = "linux")]
fn appium_default_endpoint_reachable() -> bool {
    let Ok(addr) = "127.0.0.1:4723".parse() else {
        return false;
    };
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(250)).is_ok()
}

#[cfg(target_os = "linux")]
fn appium_endpoint_reachable(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let Some(port) = url.port_or_known_default() else {
        return false;
    };
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    addrs.into_iter().any(|addr| {
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(250)).is_ok()
    })
}

#[cfg(target_os = "linux")]
fn managed_appium_endpoint_reachable() -> bool {
    let Ok(registry) = Registry::open(EntityKind::Desktop) else {
        return false;
    };
    let Ok(entities) = registry.list() else {
        return false;
    };
    entities.iter().any(|entity| {
        entity
            .rpc_endpoint
            .as_deref()
            .and_then(|endpoint| endpoint.strip_prefix("appium:"))
            .is_some_and(appium_endpoint_reachable)
    })
}

// ---------------------------------------------------------------------------
// Report builder
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn build_linux_report() -> CapabilityReport {
    let host = "linux".to_string();
    let execution_mode =
        if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
            "nested".to_string()
        } else {
            "headless".to_string()
        };

    let has_sway = has_binary("sway");
    let has_atspi = Command::new("pkg-config")
        .args(["--exists", "atspi-2"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let has_node = has_binary("node");
    let has_appium = has_binary("appium");
    let has_linux_desktop_webdriver = has_linux_desktop_webdriver_runtime();
    let default_appium_server_running = appium_default_endpoint_reachable();
    let managed_appium_server_running = managed_appium_endpoint_reachable();
    let appium_server_running = default_appium_server_running || managed_appium_server_running;
    let has_ffmpeg = has_binary("ffmpeg");
    let has_grim = has_binary("grim");
    let has_screenshot_capture =
        has_grim || (has_ffmpeg && ffmpeg_supports_input_format("x11grab"));
    let has_tesseract = has_binary("tesseract");
    let has_wf_recorder = has_binary("wf-recorder");

    let compositor_ok = has_sway
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some();

    let tree_read = build_entry(
        "tree.read",
        &[
            ("atspi-2", has_atspi),
            ("appium", has_appium),
            ("selenium-webdriver-at-spi", has_linux_desktop_webdriver),
            ("appium-server", appium_server_running),
            ("node", has_node),
        ],
    );
    let mut tree_write = build_entry(
        "tree.write",
        &[
            ("atspi-2", has_atspi),
            ("appium", has_appium),
            ("selenium-webdriver-at-spi", has_linux_desktop_webdriver),
            ("appium-server", appium_server_running),
            ("node", has_node),
        ],
    );
    apply_managed_tree_write_limitations(
        &mut tree_write,
        default_appium_server_running,
        managed_appium_server_running,
    );

    let mut caps = vec![
        // tree.read — requires AT-SPI + Appium
        tree_read,
        // tree.write — same service requirements as tree.read, plus a managed
        // sway session must expose input-capable seats for keyboard/pointer
        // commands.
        tree_write,
        // screenshot — requires compositor plus a capture backend implemented
        // by `ah desktop screenshot`.
        build_entry(
            "screenshot",
            &[
                ("compositor", compositor_ok),
                ("grim-or-ffmpeg-x11grab", has_screenshot_capture),
            ],
        ),
        // recording — implemented through wf-recorder.
        build_entry(
            "recording",
            &[
                ("compositor", compositor_ok),
                ("wf-recorder", has_wf_recorder),
            ],
        ),
        // ocr — captures a screenshot first, then runs tesseract.
        build_entry(
            "ocr",
            &[
                ("tesseract", has_tesseract),
                ("grim-or-ffmpeg-x11grab", has_screenshot_capture),
            ],
        ),
    ];
    // script, screen_reader, remote_view, browser_profile_login.
    caps.extend(agent_harbor_policy_entries());

    CapabilityReport {
        host,
        execution_mode,
        substrate: super::substrate::DesktopSubstrate::Native.as_str(),
        capabilities: caps,
    }
}

/// The capabilities of the features Agent Harbor implements itself on every
/// desktop substrate (`specs/Computer-Use/GuiAssert-Substrate.md` § "What
/// Agent Harbor delegates and what it keeps"): `script` (Agent Harbor's script
/// runner), `screen_reader` (Orca and speech capture), `remote_view` (the
/// RustDesk provider) and `browser_profile_login` (agent-owned browser
/// profiles). Shared by the native report and the GuiAssert substrate's
/// doctor, so both report them the same way.
#[cfg(target_os = "linux")]
pub(crate) fn agent_harbor_policy_entries() -> Vec<CapabilityEntry> {
    let has_node = has_binary("node");
    let has_atspi = Command::new("pkg-config")
        .args(["--exists", "atspi-2"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let compositor_ok = has_binary("sway")
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some();
    vec![
        // script — requires compositor + node
        build_entry(
            "script",
            &[("compositor", compositor_ok), ("node", has_node)],
        ),
        // screen_reader — requires AT-SPI
        build_entry("screen_reader", &[("atspi-2", has_atspi)]),
        // remote_view — requires rustdesk
        build_entry("remote_view", &[("rustdesk", has_binary("rustdesk"))]),
        // browser_profile_login — requires compositor + node
        build_entry(
            "browser_profile_login",
            &[("compositor", compositor_ok), ("node", has_node)],
        ),
    ]
}

/// No Agent Harbor policy probes off Linux yet (the macOS report has none).
#[cfg(not(target_os = "linux"))]
pub(crate) fn agent_harbor_policy_entries() -> Vec<CapabilityEntry> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn apply_managed_tree_write_limitations(
    entry: &mut CapabilityEntry,
    default_appium_server_running: bool,
    managed_appium_server_running: bool,
) {
    if entry.state != CapabilityState::Available
        || default_appium_server_running
        || !managed_appium_server_running
    {
        return;
    }

    if let Some(details) = managed_tree_write_limitation() {
        entry.state = CapabilityState::Degraded;
        entry.reason_code = Some("input_not_available".to_string());
        entry.details = Some(format!(
            "{details}; managed keyboard and output-bound virtual-pointer protocols must both be available"
        ));
        if !entry.requires.iter().any(|requirement| requirement == "managed-sway-input") {
            entry.requires.push("managed-sway-input".to_string());
        }
    }
}

#[cfg(target_os = "linux")]
fn managed_tree_write_limitation() -> Option<String> {
    let registry = Registry::open(EntityKind::Desktop).ok()?;
    let entities = registry.list().ok()?;
    let mut first_error = None;

    for entity in entities.iter().filter(|entity| {
        entity
            .rpc_endpoint
            .as_deref()
            .and_then(|endpoint| endpoint.strip_prefix("appium:"))
            .is_some_and(appium_endpoint_reachable)
    }) {
        match session::ensure_managed_sway_accepts_input(entity) {
            Ok(()) => return None,
            Err(error) if first_error.is_none() => first_error = Some(error.to_string()),
            Err(_) => {}
        }
    }

    first_error
}

#[cfg(target_os = "linux")]
fn build_entry(feature: &str, deps: &[(&str, bool)]) -> CapabilityEntry {
    let missing: Vec<String> =
        deps.iter().filter(|(_, ok)| !ok).map(|(name, _)| name.to_string()).collect();
    let missing_packages: Vec<String> = missing
        .iter()
        .filter(|name| name.as_str() != "appium-server")
        .cloned()
        .collect();
    let missing_services: Vec<String> = missing
        .iter()
        .filter(|name| name.as_str() == "appium-server")
        .cloned()
        .collect();

    let requires: Vec<String> = deps.iter().map(|(name, _)| name.to_string()).collect();

    if missing.is_empty() {
        CapabilityEntry {
            feature: feature.to_string(),
            state: CapabilityState::Available,
            requires,
            reason_code: None,
            details: None,
        }
    } else {
        let reason_code = if missing_packages.is_empty() && !missing_services.is_empty() {
            "service_not_running"
        } else {
            "missing_dependency"
        };
        let details = missing_dependency_details(&missing_packages, &missing_services);
        CapabilityEntry {
            feature: feature.to_string(),
            state: CapabilityState::Unavailable,
            requires,
            reason_code: Some(reason_code.to_string()),
            details: Some(details),
        }
    }
}

#[cfg(target_os = "linux")]
fn missing_dependency_details(missing_packages: &[String], missing_services: &[String]) -> String {
    let mut parts = Vec::new();
    if !missing_packages.is_empty() {
        parts.push(format!("Missing: {}", missing_packages.join(", ")));
    }
    if !missing_services.is_empty() {
        parts.push(format!("Not running: {}", missing_services.join(", ")));
    }
    parts.join("; ")
}

// ---------------------------------------------------------------------------
// Human-readable rendering
// ---------------------------------------------------------------------------

pub(crate) fn render_human(report: &CapabilityReport) {
    println!("Desktop Automation Doctor");
    println!("========================");
    println!("Host:            {}", report.host);
    println!("Execution mode:  {}", report.execution_mode);
    println!("Substrate:       {}", report.substrate);
    println!();
    println!("{:<25} {:<14} DETAILS", "FEATURE", "STATE");
    println!("{}", "-".repeat(70));
    for cap in &report.capabilities {
        let details = cap.details.as_deref().or(cap.reason_code.as_deref()).unwrap_or("");
        println!("{:<25} {:<14} {}", cap.feature, cap.state, details);
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

impl DoctorArgs {
    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_doctor(&ga, &self).await;
        }
        #[cfg(target_os = "macos")]
        {
            if self.request_permissions && !super::macos_substrate::is_trusted(false) {
                eprintln!(
                    "Requesting macOS Accessibility permission; approve the system dialog, \
                     then re-run `ah desktop doctor` to confirm."
                );
                // Raising the prompt is the whole point of the flag; the return
                // value is the pre-prompt state and is deliberately ignored.
                let _ = super::macos_substrate::is_trusted(true);
            }

            let report = build_macos_report();
            if self.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                render_human(&report);
            }
            return Ok(());
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            if self.json {
                let report = CapabilityReport {
                    host: std::env::consts::OS.to_string(),
                    execution_mode: "native".to_string(),
                    substrate: super::substrate::DesktopSubstrate::Native.as_str(),
                    capabilities: vec![],
                };
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                eprintln!(
                    "Desktop automation is implemented for Linux and macOS; \
                     this platform has no accessibility provider."
                );
            }
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        {
            let report = build_linux_report();
            if self.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                render_human(&report);
            }
            Ok(())
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use ah_automation_sessions::{NewEntity, read_process_info};
    use std::fs;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var_os(key);
            unsafe {
                std::env::set_var(key, value);
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    fn write_test_log(name: &str, body: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("desktop-doctor");
        fs::create_dir_all(&dir).expect("create desktop doctor test log dir");
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("system time").as_nanos();
        let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        fs::write(&path, body).expect("write desktop doctor test log");
        path
    }

    fn log_failure_hint(path: &PathBuf) -> String {
        format!(
            "log={} size={} bytes",
            path.display(),
            fs::metadata(path).map(|m| m.len()).unwrap_or(0)
        )
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ffmpeg_formats_parser_requires_input_demuxer_token() {
        let formats = "\
 D  x11grab         X11 screen capture\n\
 E  image2          image2 sequence\n\
 D  kmsgrab         KMS screen capture\n";

        assert!(ffmpeg_formats_contain_input(formats, "x11grab"));
        assert!(ffmpeg_formats_contain_input(formats, "kmsgrab"));
        assert!(
            !ffmpeg_formats_contain_input(formats, "image2"),
            "encoders alone cannot satisfy screenshot capture"
        );
        assert!(
            !ffmpeg_formats_contain_input(formats, "grab"),
            "format matching must use exact tokens, not substrings"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn appium_driver_parser_requires_linux_driver_key() {
        assert!(appium_driver_list_has_linux_driver(
            r#"{"linux":{"pkgName":"selenium-webdriver-at-spi"}}"#
        ));
        assert!(
            !appium_driver_list_has_linux_driver("{}"),
            "an installed Appium binary without the Linux driver is not usable for tree commands"
        );
        assert!(!appium_driver_list_has_linux_driver("not json"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tree_dependencies_report_linux_atspi_runtime_name() {
        let entry = build_entry(
            "tree.read",
            &[
                ("atspi-2", true),
                ("appium", true),
                ("selenium-webdriver-at-spi", false),
                ("appium-server", false),
                ("node", true),
            ],
        );

        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(
            entry.details.as_deref(),
            Some("Missing: selenium-webdriver-at-spi; Not running: appium-server")
        );
        assert!(
            !entry.requires.iter().any(|dep| dep == "appium-linux-driver"),
            "doctor output should not reference the obsolete npm driver name"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_entry_reports_all_missing_dependencies() {
        let entry = build_entry(
            "screenshot",
            &[("compositor", true), ("grim-or-ffmpeg-x11grab", false)],
        );

        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(entry.reason_code.as_deref(), Some("missing_dependency"));
        assert_eq!(
            entry.details.as_deref(),
            Some("Missing: grim-or-ffmpeg-x11grab")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_entry_reports_stopped_appium_server_as_service_not_running() {
        let entry = build_entry(
            "tree.read",
            &[
                ("atspi-2", true),
                ("appium", true),
                ("selenium-webdriver-at-spi", true),
                ("appium-server", false),
                ("node", true),
            ],
        );

        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(entry.reason_code.as_deref(), Some("service_not_running"));
        assert_eq!(entry.details.as_deref(), Some("Not running: appium-server"));
    }

    #[test]
    #[serial_test::serial(env, desktop_doctor_env)]
    fn managed_desktop_session_satisfies_appium_server_probe() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log = write_test_log(
            "managed-desktop-session-appium-probe",
            "verifies ah desktop doctor treats a live managed WebDriver endpoint as tree service availability\n",
        );
        let temp = tempfile::tempdir().expect("temp registry dir");
        let _env = EnvGuard::set("AH_AUTOMATION_SESSIONS_DIR", temp.path());
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake WebDriver listener");
        let endpoint = format!(
            "http://{}",
            listener.local_addr().expect("listener address")
        );
        let process = read_process_info(std::process::id())
            .expect("read current process")
            .expect("current process should be visible");
        let registry = Registry::open(EntityKind::Desktop).expect("open desktop registry");
        registry
            .register(NewEntity {
                id: "d-managed-doctor-test".to_string(),
                name: None,
                profile: "local".to_string(),
                pid: process.pid,
                pid_start_time: process.start_time,
                owner_pid: process.pid,
                owner_pid_start_time: process.start_time,
                rpc_endpoint: Some(format!("appium:{endpoint}")),
                idle_timeout: Duration::from_secs(1800),
            })
            .expect("register fake managed desktop session");

        assert!(
            managed_appium_endpoint_reachable(),
            "managed Appium endpoint should satisfy doctor service probe; {}",
            log_failure_hint(&log)
        );

        let entry = build_entry(
            "tree.read",
            &[
                ("atspi-2", true),
                ("appium", true),
                ("selenium-webdriver-at-spi", true),
                ("appium-server", managed_appium_endpoint_reachable()),
                ("node", true),
            ],
        );
        assert_eq!(
            entry.state,
            CapabilityState::Available,
            "tree.read should be available when a managed WebDriver session is alive; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    #[serial_test::serial(env, desktop_doctor_env)]
    fn managed_desktop_session_without_seat0_degrades_tree_write() {
        let _env = crate::test_env::EnvSnapshot::take();
        use std::os::unix::fs::PermissionsExt;

        let log = write_test_log(
            "managed-desktop-session-no-seat0",
            "verifies ah desktop doctor does not report tree.write as fully available for managed sway sessions without seat0\n",
        );
        let temp = tempfile::tempdir().expect("temp registry dir");
        let runtime_dir = temp.path().join("runtime");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");
        let fake_bin = temp.path().join("fake-bin");
        fs::create_dir_all(&fake_bin).expect("fake bin dir");
        let swaymsg = fake_bin.join("swaymsg");
        fs::write(
            &swaymsg,
            "#!/bin/sh\nset -eu\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"other-seat\",\"capabilities\":3,\"devices\":[{\"name\":\"keyboard\"}]}]\\n' ;;\nesac\n",
        )
        .expect("write fake swaymsg");
        let mut permissions = fs::metadata(&swaymsg).expect("fake swaymsg metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&swaymsg, permissions).expect("chmod fake swaymsg");

        let _sessions_env = EnvGuard::set("AH_AUTOMATION_SESSIONS_DIR", temp.path());
        let _runtime_env = EnvGuard::set("XDG_RUNTIME_DIR", &runtime_dir);
        let _path_env = EnvGuard::set("PATH", &fake_bin);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake WebDriver listener");
        let endpoint = format!(
            "http://{}",
            listener.local_addr().expect("listener address")
        );
        let process = read_process_info(std::process::id())
            .expect("read current process")
            .expect("current process should be visible");
        fs::write(
            runtime_dir.join(format!("ah-cu-{}-doctor-ipc", process.pid)),
            "",
        )
        .expect("fake sway IPC socket marker");

        let registry = Registry::open(EntityKind::Desktop).expect("open desktop registry");
        registry
            .register(NewEntity {
                id: "d-managed-doctor-no-input".to_string(),
                name: None,
                profile: "local".to_string(),
                pid: process.pid,
                pid_start_time: process.start_time,
                owner_pid: process.pid,
                owner_pid_start_time: process.start_time,
                rpc_endpoint: Some(format!("appium:{endpoint}")),
                idle_timeout: Duration::from_secs(1800),
            })
            .expect("register fake managed desktop session");

        let mut entry = build_entry(
            "tree.write",
            &[
                ("atspi-2", true),
                ("appium", true),
                ("selenium-webdriver-at-spi", true),
                ("appium-server", managed_appium_endpoint_reachable()),
                ("node", true),
            ],
        );
        apply_managed_tree_write_limitations(&mut entry, false, true);

        assert_eq!(
            entry.state,
            CapabilityState::Degraded,
            "tree.write should be degraded when only managed sessions are reachable and Sway has no seat0; {}",
            log_failure_hint(&log)
        );
        assert_eq!(entry.reason_code.as_deref(), Some("input_not_available"));
        assert!(
            entry.requires.iter().any(|requirement| requirement == "managed-sway-input"),
            "degraded tree.write entry should expose the managed input requirement: {entry:?}; {}",
            log_failure_hint(&log)
        );
        let details = entry.details.as_deref().unwrap_or_default();
        assert!(
            details.contains("no seat0") && details.contains("output-bound virtual-pointer"),
            "degraded tree.write details should explain the unavailable managed seat: {entry:?}; {}",
            log_failure_hint(&log)
        );
    }
}

// ---------------------------------------------------------------------------
// macOS probes
// ---------------------------------------------------------------------------

/// Probe the macOS host for desktop-automation capability.
///
/// macOS cannot host an isolated GUI login session, so the execution mode is
/// always `local`: automation drives the desktop the operator is logged into.
/// Everything hinges on one grant — Accessibility — so that is reported first
/// and every dependent capability degrades in step with it.
#[cfg(target_os = "macos")]
fn build_macos_report() -> CapabilityReport {
    use super::macos_substrate;

    let trusted = macos_substrate::is_trusted(false);

    let gated = |feature: &str, details: &str| CapabilityEntry {
        feature: feature.to_string(),
        state: if trusted {
            CapabilityState::Supported
        } else {
            CapabilityState::Unavailable
        },
        requires: vec!["accessibility-permission".to_string()],
        reason_code: (!trusted).then(|| "accessibility_permission_denied".to_string()),
        details: Some(details.to_string()),
    };

    let mut capabilities = vec![CapabilityEntry {
        feature: "accessibility-permission".to_string(),
        state: if trusted {
            CapabilityState::Supported
        } else {
            CapabilityState::Unavailable
        },
        requires: vec![],
        reason_code: (!trusted).then(|| "accessibility_permission_denied".to_string()),
        details: Some(if trusted {
            "granted".to_string()
        } else {
            "Grant in System Settings → Privacy & Security → Accessibility. \
             When running from a terminal the grant attaches to the terminal app."
                .to_string()
        }),
    }];

    capabilities.push(gated("tree.read", "AXUIElement accessibility tree"));
    capabilities.push(gated(
        "tree.write",
        "AXUIElement actions (press, confirm, focus)",
    ));
    capabilities.push(gated("input.keyboard", "CGEvent keyboard synthesis"));
    capabilities.push(gated("input.pointer", "CGEvent pointer synthesis"));

    // Application enumeration goes through lsappinfo, which needs no grant.
    let lsappinfo = std::process::Command::new("lsappinfo")
        .arg("list")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    capabilities.push(CapabilityEntry {
        feature: "apps.enumerate".to_string(),
        state: if lsappinfo {
            CapabilityState::Supported
        } else {
            CapabilityState::Unavailable
        },
        requires: vec!["lsappinfo".to_string()],
        reason_code: (!lsappinfo).then(|| "lsappinfo_unavailable".to_string()),
        details: Some("lsappinfo list".to_string()),
    });

    // Screen capture is a separate TCC grant from Accessibility; screencapture
    // itself is always present, so report it as available-but-unverified rather
    // than claiming a permission we have not probed.
    capabilities.push(CapabilityEntry {
        feature: "screenshot".to_string(),
        state: CapabilityState::Available,
        requires: vec!["screen-recording-permission".to_string()],
        reason_code: None,
        details: Some(
            "screencapture(1); Screen Recording is a distinct grant from Accessibility".to_string(),
        ),
    });

    CapabilityReport {
        host: "macos".to_string(),
        execution_mode: "local".to_string(),
        substrate: super::substrate::DesktopSubstrate::Native.as_str(),
        capabilities,
    }
}
