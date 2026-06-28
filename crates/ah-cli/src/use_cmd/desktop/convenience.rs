// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {launch,list-apps}` — convenience subcommands.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use anyhow::{Context, Result};
use clap::Args;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Launch an application and wait for it to appear in the accessibility tree.
#[derive(Args, Clone, Debug)]
pub struct LaunchArgs {
    /// Command to execute (e.g., "firefox", "gedit").
    pub command: String,

    /// Arguments to pass to the command.
    #[arg(trailing_var_arg = true)]
    pub args: Vec<String>,

    /// Timeout in seconds to wait for the app to appear in the tree.
    #[arg(long, default_value = "15")]
    pub timeout: u64,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command.
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint.
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

/// List running applications with their accessibility status.
#[derive(Args, Clone, Debug)]
pub struct ListAppsArgs {
    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command.
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint.
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl LaunchArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop launch is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        use ah_domain_types::desktop_protocol::DesktopResult;
        use std::time::{Duration, Instant};

        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;

        // 1. Spawn the process (detached).
        let mut launched = spawn_app_for_target(&target, &self.command, &self.args)?;

        if !self.json {
            eprintln!(
                "Launched '{}' ({}), waiting up to {}s for it to appear in the tree...",
                self.command,
                launched.pid_label(),
                self.timeout
            );
        }

        // 2. Poll the accessibility tree until we see an application
        //    whose name matches the command (case-insensitive substring).
        let deadline = Instant::now() + Duration::from_secs(self.timeout);
        let poll_interval = Duration::from_millis(500);
        let search_name = app_search_name(&self.command);

        loop {
            if let Ok(apps) = list_apps_from_target(&target).await {
                if let Some(found) = apps.iter().find(|app| app_matches(app, &search_name)) {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: target.entity.id.clone(),
                            command: "desktop_launch".into(),
                            success: true,
                            data: Some(serde_json::json!({
                                "launched": self.command,
                                "args": self.args,
                                "pid": launched.pid,
                                "launch_method": launched.method,
                                "app_name": found.name,
                                "app_id": found.app_id.as_deref(),
                                "app_role": found.role,
                            })),
                            error: None,
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                    } else {
                        println!(
                            "Application '{}' appeared in the tree (role: {}).",
                            found.name, found.role
                        );
                    }
                    return Ok(());
                }
            }

            if Instant::now() >= deadline {
                if launched.is_confirmed_running() {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: target.entity.id.clone(),
                            command: "desktop_launch".into(),
                            success: true,
                            data: Some(serde_json::json!({
                                "launched": self.command,
                                "args": self.args,
                                "pid": launched.pid,
                                "launch_method": launched.method,
                                "tree_confirmed": false,
                                "warning": format!(
                                    "App '{}' is running but did not appear in the accessibility tree within {}s",
                                    self.command,
                                    self.timeout
                                ),
                            })),
                            error: None,
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                    } else {
                        println!(
                            "Application '{}' is running, but did not appear in the accessibility tree within {}s.",
                            self.command, self.timeout
                        );
                    }
                    return Ok(());
                }

                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_launch".into(),
                        success: false,
                            data: Some(serde_json::json!({
                                "launched": self.command,
                                "args": self.args,
                                "pid": launched.pid,
                                "launch_method": launched.method,
                            })),
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: target.entity.id.clone(),
                            source: "launch".into(),
                            capability: "tree.read".into(),
                            code: "LAUNCH_TIMEOUT".into(),
                            message: format!(
                                "App '{}' did not appear in the tree within {}s",
                                self.command, self.timeout
                            ),
                            recovery_hint: "The app may have started but is not exposing accessibility. Check with 'ah desktop tree'.".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    anyhow::bail!(
                        "App '{}' did not appear in the tree within {}s",
                        self.command,
                        self.timeout
                    );
                } else {
                    anyhow::bail!(
                        "Timeout after {}s: '{}' did not appear in the accessibility tree. \
                         The process was launched ({}) but may not expose accessibility.",
                        self.timeout,
                        self.command,
                        launched.pid_label(),
                    );
                }
            }

            tokio::time::sleep(poll_interval).await;
        }
    }
}

impl ListAppsArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop list-apps is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;
        let apps = list_apps_from_target(&target).await?;

        if self.json {
            println!("{}", serde_json::to_string_pretty(&apps)?);
        } else {
            if apps.is_empty() {
                println!("No applications found in the accessibility tree.");
            } else {
                println!("{:<30} {:<20} STATES", "NAME", "ROLE");
                println!("{}", "-".repeat(70));
                for app in &apps {
                    let states = if app.states.is_empty() {
                        "-".to_string()
                    } else {
                        app.states.join(", ")
                    };
                    println!("{:<30} {:<20} {}", app.name, app.role, states);
                }
                println!("\n{} application(s) found.", apps.len());
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
struct LaunchedApp {
    pid: Option<u32>,
    method: &'static str,
    child: Option<std::process::Child>,
}

#[cfg(target_os = "linux")]
impl LaunchedApp {
    fn pid_label(&self) -> String {
        self.pid
            .map(|pid| format!("pid {pid}"))
            .unwrap_or_else(|| format!("method {}", self.method))
    }

    fn is_confirmed_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            if !matches!(child.try_wait(), Ok(None)) {
                return false;
            }

            // A zero-second launch timeout can race very short-lived commands.
            // Confirm once more after a small grace period so `true`/`false`
            // do not look like long-running GUI applications.
            std::thread::sleep(std::time::Duration::from_millis(50));
            return matches!(child.try_wait(), Ok(None));
        }

        self.pid.is_some_and(process_id_is_active)
    }
}

#[cfg(target_os = "linux")]
fn spawn_app_for_target(
    target: &super::session::DesktopTargetSession,
    command: &str,
    args: &[String],
) -> Result<LaunchedApp> {
    if !target.is_mock() {
        if let Some(sway_socket) = super::session::sway_ipc_socket_for_entity(&target.entity) {
            return spawn_app_via_sway(&sway_socket, target, command, args);
        }
    }

    let mut cmd = std::process::Command::new(command);
    cmd.args(args);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    apply_target_environment(target, &mut cmd)?;
    configure_detached_app_process(&mut cmd);

    let child = cmd.spawn().with_context(|| format!("Failed to launch '{command}'"))?;
    let pid = child.id();
    Ok(LaunchedApp {
        pid: Some(pid),
        method: "direct",
        child: Some(child),
    })
}

#[cfg(target_os = "linux")]
fn spawn_app_via_sway(
    sway_socket: &std::path::Path,
    target: &super::session::DesktopTargetSession,
    command: &str,
    args: &[String],
) -> Result<LaunchedApp> {
    let launch_wrapper = SwayLaunchWrapper::new()
        .context("create temporary wrapper for compositor-launched desktop application")?;
    let command_line = sway_exec_command_line(target, command, args, Some(launch_wrapper.path()))?;
    let output = std::process::Command::new("swaymsg")
        .env("SWAYSOCK", sway_socket)
        .arg("exec")
        .arg(&command_line)
        .output()
        .with_context(|| {
            format!(
                "launch '{command}' through sway IPC {}",
                sway_socket.display()
            )
        })?;
    if !output.status.success() {
        anyhow::bail!(
            "swaymsg exec failed with {}: {}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let pid = read_sway_launch_pid(
        launch_wrapper.pid_marker(),
        std::time::Duration::from_secs(2),
    )?;
    Ok(LaunchedApp {
        pid,
        method: "swaymsg",
        child: None,
    })
}

#[cfg(target_os = "linux")]
struct SwayLaunchWrapper {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    pid_marker: std::path::PathBuf,
}

#[cfg(target_os = "linux")]
impl SwayLaunchWrapper {
    fn new() -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::Builder::new().prefix("ah-desktop-launch-").tempdir()?;
        let path = dir.path().join("launch-wrapper");
        let pid_marker = dir.path().join("pid");
        let script = format!(
            "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$$\" > {}\nexec \"$@\"\n",
            shell_words::quote(pid_marker.to_string_lossy().as_ref())
        );
        std::fs::write(&path, script)
            .with_context(|| format!("write desktop launch wrapper {}", path.display()))?;
        let mut permissions = std::fs::metadata(&path)
            .with_context(|| format!("stat desktop launch wrapper {}", path.display()))?
            .permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&path, permissions)
            .with_context(|| format!("chmod desktop launch wrapper {}", path.display()))?;
        Ok(Self {
            _dir: dir,
            path,
            pid_marker,
        })
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn pid_marker(&self) -> &std::path::Path {
        &self.pid_marker
    }
}

#[cfg(target_os = "linux")]
fn sway_exec_command_line(
    target: &super::session::DesktopTargetSession,
    command: &str,
    args: &[String],
    launch_wrapper: Option<&std::path::Path>,
) -> Result<String> {
    let mut words = vec![
        "env".to_string(),
        "-u".to_string(),
        "DISPLAY".to_string(),
        "-u".to_string(),
        "NO_AT_BRIDGE".to_string(),
        "-u".to_string(),
        "GTK_A11Y".to_string(),
    ];

    if let Some(metadata) = super::session::load_metadata(&target.entity.id)? {
        let display_handle = metadata.display_handle.trim();
        if !display_handle.is_empty()
            && display_handle != "unknown-display"
            && !display_handle.starts_with(':')
        {
            words.push(format!("WAYLAND_DISPLAY={display_handle}"));
            words.push("XDG_SESSION_TYPE=wayland".to_string());
        }

        let accessibility_handle = metadata.accessibility_handle.trim();
        if !accessibility_handle.is_empty() && accessibility_handle != "unknown-dbus" {
            words.push(format!("DBUS_SESSION_BUS_ADDRESS={accessibility_handle}"));
        }
    }

    if let Some(launch_wrapper) = launch_wrapper {
        words.push(launch_wrapper.display().to_string());
    }

    words.push(command.to_string());
    words.extend(args.iter().cloned());
    Ok(shell_words::join(words.iter().map(String::as_str)))
}

#[cfg(target_os = "linux")]
fn read_sway_launch_pid(
    path: &std::path::Path,
    timeout: std::time::Duration,
) -> Result<Option<u32>> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match std::fs::read_to_string(path) {
            Ok(contents) => {
                let trimmed = contents.trim();
                if !trimmed.is_empty() {
                    let pid = trimmed.parse::<u32>().with_context(|| {
                        format!("parse compositor launch pid marker {trimmed:?}")
                    })?;
                    return Ok(Some(pid));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("read compositor launch pid marker {}", path.display())
                });
            }
        }

        if std::time::Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[cfg(target_os = "linux")]
fn process_id_is_active(pid: u32) -> bool {
    let stat_path = format!("/proc/{pid}/stat");
    let Ok(stat) = std::fs::read_to_string(stat_path) else {
        return false;
    };
    let Some((_, after_name)) = stat.rsplit_once(") ") else {
        return false;
    };
    after_name.chars().next().is_some_and(|state| state != 'Z')
}

#[cfg(target_os = "linux")]
fn apply_target_environment(
    target: &super::session::DesktopTargetSession,
    cmd: &mut std::process::Command,
) -> Result<()> {
    if target.is_mock() {
        return Ok(());
    }

    let Some(metadata) = super::session::load_metadata(&target.entity.id)? else {
        return Ok(());
    };

    let display_handle = metadata.display_handle.trim();
    if !display_handle.is_empty() && display_handle != "unknown-display" {
        if display_handle.starts_with(':') {
            cmd.env("DISPLAY", display_handle);
        } else {
            cmd.env("WAYLAND_DISPLAY", display_handle);
            cmd.env("XDG_SESSION_TYPE", "wayland");
            cmd.env_remove("DISPLAY");
        }
    }

    let accessibility_handle = metadata.accessibility_handle.trim();
    if !accessibility_handle.is_empty() && accessibility_handle != "unknown-dbus" {
        cmd.env("DBUS_SESSION_BUS_ADDRESS", accessibility_handle);
    }
    cmd.env_remove("NO_AT_BRIDGE");
    cmd.env_remove("GTK_A11Y");

    Ok(())
}

#[cfg(target_os = "linux")]
#[cfg(unix)]
fn configure_detached_app_process(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    cmd.process_group(0);
}

#[cfg(target_os = "linux")]
#[cfg(not(unix))]
fn configure_detached_app_process(_cmd: &mut std::process::Command) {}

#[cfg(target_os = "linux")]
fn app_search_name(command: &str) -> String {
    std::path::Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command)
        .to_lowercase()
}

#[cfg(target_os = "linux")]
fn app_name_matches(accessible_name: &str, command_name: &str) -> bool {
    let accessible_lower = accessible_name.to_lowercase();
    let command_lower = command_name.to_lowercase();
    if accessible_lower.contains(&command_lower) {
        return true;
    }
    normalize_app_name(&accessible_lower).contains(&normalize_app_name(&command_lower))
}

#[cfg(target_os = "linux")]
fn normalize_app_name(value: &str) -> String {
    value.chars().filter(|ch| ch.is_alphanumeric()).collect()
}

#[cfg(target_os = "linux")]
fn app_matches(app: &AppInfo, command_name: &str) -> bool {
    app_name_matches(&app.name, command_name)
        || app
            .app_id
            .as_deref()
            .is_some_and(|app_id| app_name_matches(app_id, command_name))
}

/// A summary of a running application from the tree.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    pub role: String,
    pub states: Vec<String>,
    pub child_count: usize,
}

/// Fetch the accessibility tree and extract top-level application nodes.
#[cfg(target_os = "linux")]
async fn list_apps_from_target(
    target: &super::session::DesktopTargetSession,
) -> Result<Vec<AppInfo>> {
    if target.is_mock() {
        let tree = super::session::mock_tree(target);
        return Ok(vec![AppInfo {
            name: tree.name,
            app_id: None,
            role: tree.role,
            states: tree.states,
            child_count: tree.children.len(),
        }]);
    }

    match list_apps_from_appium(target).await {
        Ok(apps) if !apps.is_empty() => Ok(apps),
        Ok(apps) => {
            let sway_apps = list_apps_from_sway(target).unwrap_or_default();
            if sway_apps.is_empty() {
                Ok(apps)
            } else {
                Ok(sway_apps)
            }
        }
        Err(error) => {
            let sway_apps = list_apps_from_sway(target).unwrap_or_default();
            if sway_apps.is_empty() {
                Err(error)
            } else {
                Ok(sway_apps)
            }
        }
    }
}

#[cfg(target_os = "linux")]
async fn list_apps_from_appium(
    target: &super::session::DesktopTargetSession,
) -> Result<Vec<AppInfo>> {
    use super::tree::appium_client::AppiumClient;

    let client = AppiumClient::new(target.endpoint());
    client.check_status().await?;
    let session_id = client.create_session(None).await?;
    let source_result = client.get_source(&session_id).await;
    let _ = client.delete_session(&session_id).await;
    let source = source_result?;
    let tree = super::tree::parse_atspi_source(&source, 1)?;

    // The root is typically a "desktop frame" or similar; its children
    // are the running applications.
    let mut apps = Vec::new();

    // If root itself is an application, include it.
    if tree.role.eq_ignore_ascii_case("application") {
        apps.push(AppInfo {
            name: tree.name.clone(),
            app_id: None,
            role: tree.role.clone(),
            states: tree.states.clone(),
            child_count: tree.children.len(),
        });
    }

    // Check children for application-role nodes.
    for child in &tree.children {
        if child.role.eq_ignore_ascii_case("application")
            || child.role.eq_ignore_ascii_case("frame")
            || child.role.eq_ignore_ascii_case("window")
        {
            apps.push(AppInfo {
                name: child.name.clone(),
                app_id: None,
                role: child.role.clone(),
                states: child.states.clone(),
                child_count: child.children.len(),
            });
        }
    }

    Ok(apps)
}

#[cfg(target_os = "linux")]
fn list_apps_from_sway(target: &super::session::DesktopTargetSession) -> Result<Vec<AppInfo>> {
    let Some(socket) = super::session::sway_ipc_socket_for_entity(&target.entity) else {
        return Ok(Vec::new());
    };
    let output = std::process::Command::new("swaymsg")
        .env("SWAYSOCK", &socket)
        .args(["-t", "get_tree"])
        .output()
        .with_context(|| format!("query sway tree through {}", socket.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "swaymsg get_tree failed with {}: {}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let tree: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("parse sway tree JSON")?;
    let mut apps = Vec::new();
    collect_sway_apps(&tree, &mut apps);
    Ok(apps)
}

#[cfg(target_os = "linux")]
fn collect_sway_apps(node: &serde_json::Value, apps: &mut Vec<AppInfo>) {
    if node.get("type").and_then(serde_json::Value::as_str) == Some("con") {
        let name = node.get("name").and_then(serde_json::Value::as_str).unwrap_or_default();
        let app_id = node.get("app_id").and_then(serde_json::Value::as_str).unwrap_or_default();
        if !name.is_empty() || !app_id.is_empty() {
            let mut states = Vec::new();
            if node.get("focused").and_then(serde_json::Value::as_bool).unwrap_or(false) {
                states.push("focused".to_string());
            }
            if node.get("visible").and_then(serde_json::Value::as_bool).unwrap_or(false) {
                states.push("visible".to_string());
            }
            let child_count = node
                .get("nodes")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            apps.push(AppInfo {
                name: if name.is_empty() {
                    app_id.to_string()
                } else {
                    name.to_string()
                },
                app_id: if app_id.is_empty() {
                    None
                } else {
                    Some(app_id.to_string())
                },
                role: "application".to_string(),
                states,
                child_count,
            });
        }
    }

    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(key).and_then(serde_json::Value::as_array) {
            for child in children {
                collect_sway_apps(child, apps);
            }
        }
    }
}
