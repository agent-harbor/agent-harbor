// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {launch,list-apps}` — convenience subcommands.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_core::desktop_input::DesktopOp;
#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
#[cfg(target_os = "linux")]
use ah_process_output::ReliableWaitWithOutput;
use anyhow::{Context, Result};
use clap::Args;

#[cfg(target_os = "linux")]
const CHROMIUM_ACCESSIBILITY_FLAG: &str = "--force-renderer-accessibility";
#[cfg(target_os = "linux")]
const CHROMIUM_ACCESSIBILITY_ENV: &str = "ACCESSIBILITY_ENABLED";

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
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_launch(&ga, &self).await;
        }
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
    /// Print the application list in the verb's two formats. Shared by the
    /// direct and the daemon-routed paths, so both print the same text.
    fn print(&self, apps: &[ah_domain_types::desktop_protocol::MacAppSummary]) -> Result<()> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(apps)?);
        } else {
            for app in apps {
                println!("{} (pid {})", app.name, app.pid);
            }
            println!("\n{} application(s).", apps.len());
        }
        Ok(())
    }

    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_list_apps(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon lists the applications under its own grant.
        if super::daemon_input::routed() {
            let apps: Vec<ah_domain_types::desktop_protocol::MacAppSummary> =
                super::daemon_input::perform_data(DesktopOp::ListApps, "the application list")
                    .await?;
            return self.print(&apps);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            #[cfg(target_os = "macos")]
            {
                // Computer-Use M3.c. The routing lives in `provider.rs`, not
                // here, so the MCP server's `desktop_list_apps` tool executes
                // the *same* code path this verb does rather than a second
                // implementation of it. `lsappinfo` answers for the *caller's*
                // Launch Services session, so on the managed image an SSH child
                // enumerates its own (empty) session rather than the isolated
                // one — a silently impoverished answer rather than a refusal,
                // which is precisely why this verb has to be dispatched too.
                let apps: Vec<ah_domain_types::desktop_protocol::MacAppSummary> =
                    super::provider::list_apps().await?;
                return self.print(&apps);
            }

            #[cfg(not(target_os = "macos"))]
            anyhow::bail!(
                "desktop automation is implemented for Linux and macOS; \
                 this platform has no accessibility provider"
            );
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

    let launch_args = desktop_launch_args(command, args);
    let mut cmd = std::process::Command::new(command);
    cmd.args(launch_args.as_ref());
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    apply_target_environment(target, &mut cmd)?;
    if is_chromium_or_electron_executable(command) {
        // Chromium's renderer switch exposes its internal accessibility tree,
        // while the Linux platform bridge additionally requires this
        // environment opt-in before it registers on AT-SPI.
        // https://chromium.googlesource.com/chromium/src/+/HEAD/ui/accessibility/platform/atk_util_auralinux.cc
        cmd.env(CHROMIUM_ACCESSIBILITY_ENV, "1");
    }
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
        .reliable_output()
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

/// Toolkit variables that pin an application to one windowing backend.
///
/// A managed Wayland session is entered from whatever environment the caller
/// has, and the compositor passes that environment on to everything it
/// starts. A caller under X11 tooling (an Xvfb test wrapper, an X11 desktop)
/// commonly exports `GDK_BACKEND=x11` or `QT_QPA_PLATFORM=xcb`; with the
/// session's `DISPLAY` removed, a GTK or Qt application launched into the
/// session would then fail to open any display and never appear. Unset, each
/// toolkit picks Wayland from `WAYLAND_DISPLAY` itself.
/// See <https://docs.gtk.org/gtk4/running.html#gdk_backend> and
/// <https://doc.qt.io/qt-6/embedded-linux.html#platform-plugins-for-windowing-systems-on-embedded-linux-devices>.
#[cfg(target_os = "linux")]
const WAYLAND_SESSION_BACKEND_OVERRIDES: &[&str] = &["GDK_BACKEND", "QT_QPA_PLATFORM"];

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
        "-u".to_string(),
        "DBUS_SESSION_BUS_ADDRESS".to_string(),
        "-u".to_string(),
        "AT_SPI_BUS_ADDRESS".to_string(),
    ];
    // A sway session is always Wayland. `env` takes `-u` only before its
    // first assignment, so these join the other unsets.
    for key in WAYLAND_SESSION_BACKEND_OVERRIDES {
        words.push("-u".to_string());
        words.push((*key).to_string());
    }

    let metadata = super::session::load_metadata(&target.entity.id)?.ok_or_else(|| {
        anyhow::anyhow!(
            "desktop session {} has no managed environment metadata; refusing to launch through sway",
            target.entity.id
        )
    })?;
    // The `env -u DISPLAY` above already discards the caller's X display, so
    // an X11 session contributes nothing here; only a Wayland socket does.
    // Which of the two the handle names is decided in one place — see
    // [`SessionDisplay::from_session_handle`](super::session::SessionDisplay::from_session_handle).
    if let Some(super::session::SessionDisplay::Wayland(socket)) =
        super::session::SessionDisplay::from_session_handle(&metadata.display_handle)
    {
        words.push(format!("WAYLAND_DISPLAY={socket}"));
        words.push("XDG_SESSION_TYPE=wayland".to_string());
    }

    let accessibility_handle = managed_dbus_address(&metadata.accessibility_handle)?;
    words.push(format!("DBUS_SESSION_BUS_ADDRESS={accessibility_handle}"));
    let at_spi_bus_address = query_at_spi_bus_address(accessibility_handle).with_context(|| {
        format!(
            "discover AT-SPI bus address for desktop session {}",
            target.entity.id
        )
    })?;
    words.push(format!("AT_SPI_BUS_ADDRESS={at_spi_bus_address}"));
    if is_chromium_or_electron_executable(command) {
        words.push(format!("{CHROMIUM_ACCESSIBILITY_ENV}=1"));
    }

    if let Some(launch_wrapper) = launch_wrapper {
        words.push(launch_wrapper.display().to_string());
    }

    let launch_args = desktop_launch_args(command, args);
    words.push(command.to_string());
    words.extend(launch_args.iter().cloned());
    Ok(shell_words::join(words.iter().map(String::as_str)))
}

#[cfg(target_os = "linux")]
fn desktop_launch_args<'a>(command: &str, args: &'a [String]) -> std::borrow::Cow<'a, [String]> {
    if !is_chromium_or_electron_executable(command)
        || args.iter().any(|arg| {
            arg == CHROMIUM_ACCESSIBILITY_FLAG
                || arg
                    .strip_prefix(CHROMIUM_ACCESSIBILITY_FLAG)
                    .is_some_and(|suffix| suffix.starts_with('='))
        })
    {
        return std::borrow::Cow::Borrowed(args);
    }

    // Chromium disables its renderer accessibility bridge unless accessibility
    // is requested by the user or command line. The managed desktop session is
    // itself that request: without this switch Chromium/Electron connects to
    // the private D-Bus but never publishes renderer nodes on its AT-SPI bus.
    let mut launch_args = Vec::with_capacity(args.len() + 1);
    launch_args.push(CHROMIUM_ACCESSIBILITY_FLAG.to_string());
    launch_args.extend_from_slice(args);
    std::borrow::Cow::Owned(launch_args)
}

#[cfg(target_os = "linux")]
fn is_chromium_or_electron_executable(command: &str) -> bool {
    let Some(file_name) = std::path::Path::new(command).file_name().and_then(|name| name.to_str())
    else {
        return false;
    };
    let executable = file_name.strip_suffix(".exe").unwrap_or(file_name).to_ascii_lowercase();

    if matches!(
        executable.as_str(),
        "chromium"
            | "chromium-browser"
            | "chrome"
            | "chrome-wrapper"
            | "google-chrome"
            | "google-chrome-stable"
            | "google-chrome-beta"
            | "google-chrome-unstable"
            | "brave"
            | "brave-browser"
            | "microsoft-edge"
            | "microsoft-edge-stable"
            | "microsoft-edge-beta"
            | "microsoft-edge-dev"
            | "vivaldi"
            | "vivaldi-stable"
            | "electron"
            | "agent-harbor"
    ) {
        return true;
    }

    // Arch and other distributions install parallel Electron majors as
    // `electronNN` or `electron-NN`. Keep this deliberately narrower than a
    // generic `electron*` prefix so unrelated tools are not given browser flags.
    executable
        .strip_prefix("electron")
        .and_then(|suffix| suffix.strip_prefix('-').or(Some(suffix)))
        .is_some_and(|major| !major.is_empty() && major.chars().all(|ch| ch.is_ascii_digit()))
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

    // The caller may be attached to a different desktop. Build the managed
    // environment from persisted metadata rather than inheriting host display
    // or accessibility buses when metadata is absent or invalid.
    for key in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_SESSION_TYPE",
        "DBUS_SESSION_BUS_ADDRESS",
        "AT_SPI_BUS_ADDRESS",
        "NO_AT_BRIDGE",
        "GTK_A11Y",
    ] {
        cmd.env_remove(key);
    }

    let metadata = super::session::load_metadata(&target.entity.id)?.ok_or_else(|| {
        anyhow::anyhow!(
            "desktop session {} has no managed environment metadata; refusing to launch directly",
            target.entity.id
        )
    })?;

    // One classification rule for the whole desktop module — see
    // [`SessionDisplay::from_session_handle`](super::session::SessionDisplay::from_session_handle).
    // Getting this wrong is not inert here: the Wayland arm *removes* `DISPLAY`,
    // so a misclassified X session could not launch anything at all.
    match super::session::SessionDisplay::from_session_handle(&metadata.display_handle) {
        Some(super::session::SessionDisplay::X11(display)) => {
            cmd.env("DISPLAY", display);
        }
        Some(super::session::SessionDisplay::Wayland(socket)) => {
            cmd.env("WAYLAND_DISPLAY", socket);
            cmd.env("XDG_SESSION_TYPE", "wayland");
            cmd.env_remove("DISPLAY");
            for key in WAYLAND_SESSION_BACKEND_OVERRIDES {
                cmd.env_remove(key);
            }
        }
        None => {}
    }

    let accessibility_handle = managed_dbus_address(&metadata.accessibility_handle)?;
    cmd.env("DBUS_SESSION_BUS_ADDRESS", accessibility_handle);
    let at_spi_bus_address = query_at_spi_bus_address(accessibility_handle).with_context(|| {
        format!(
            "discover AT-SPI bus address for desktop session {}",
            target.entity.id
        )
    })?;
    cmd.env("AT_SPI_BUS_ADDRESS", at_spi_bus_address);

    Ok(())
}

#[cfg(target_os = "linux")]
fn managed_dbus_address(value: &str) -> Result<&str> {
    let address = value.trim();
    if address.is_empty() || address == "unknown-dbus" {
        anyhow::bail!("managed desktop session has no private D-Bus address");
    }
    validate_private_unix_bus_address(address, "managed desktop D-Bus")?;
    Ok(address)
}

#[cfg(target_os = "linux")]
fn query_at_spi_bus_address(dbus_session_bus_address: &str) -> Result<String> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    use wait_timeout::ChildExt;

    const DBUS_REPLY_TIMEOUT_MILLIS: &str = "750";
    const PROCESS_TIMEOUT: Duration = Duration::from_secs(1);
    const TOTAL_TIMEOUT: Duration = Duration::from_secs(3);
    const RETRY_DELAY: Duration = Duration::from_millis(100);

    // selenium-webdriver-at-spi-run starts org.a11y.Bus on the managed session
    // bus and obtains this address before starting WebDriver. Query that same
    // bus explicitly so neither D-Bus nor AT-SPI discovery can use the caller's
    // desktop session.
    let deadline = Instant::now() + TOTAL_TIMEOUT;
    loop {
        let mut child = std::process::Command::new("dbus-send")
            .arg(format!("--bus={dbus_session_bus_address}"))
            .arg("--print-reply=literal")
            .arg(format!("--reply-timeout={DBUS_REPLY_TIMEOUT_MILLIS}"))
            .arg("--dest=org.a11y.Bus")
            .arg("/org/a11y/bus")
            .arg("org.a11y.Bus.GetAddress")
            .env("DBUS_SESSION_BUS_ADDRESS", dbus_session_bus_address)
            .env_remove("AT_SPI_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("run dbus-send for org.a11y.Bus.GetAddress")?;

        let timed_out = child
            .wait_timeout(PROCESS_TIMEOUT)
            .context("wait for org.a11y.Bus.GetAddress")?
            .is_none();
        if timed_out {
            match child.kill() {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {}
                Err(error) => {
                    return Err(error).context("terminate timed-out org.a11y.Bus.GetAddress query");
                }
            }
        }

        let output = child
            .reliable_wait_with_output()
            .context("collect org.a11y.Bus.GetAddress output")?;
        if !timed_out && output.status.success() {
            return parse_at_spi_bus_address(&output.stdout);
        }

        let failure = if timed_out {
            format!(
                "query process exceeded {}ms{}",
                PROCESS_TIMEOUT.as_millis(),
                format_dbus_send_stderr(&output.stderr)
            )
        } else {
            format!(
                "dbus-send exited with {}{}",
                output.status,
                format_dbus_send_stderr(&output.stderr)
            )
        };
        if Instant::now() >= deadline {
            anyhow::bail!(
                "org.a11y.Bus.GetAddress remained unavailable on the managed desktop D-Bus session for {}s: {failure}",
                TOTAL_TIMEOUT.as_secs()
            );
        }
        std::thread::sleep(RETRY_DELAY.min(deadline.saturating_duration_since(Instant::now())));
    }
}

#[cfg(target_os = "linux")]
fn parse_at_spi_bus_address(stdout: &[u8]) -> Result<String> {
    let output =
        std::str::from_utf8(stdout).context("org.a11y.Bus.GetAddress returned non-UTF-8 output")?;
    // dbus-send --print-reply=literal prefixes scalar values with spaces.
    let address = output.trim();
    if address.is_empty() {
        anyhow::bail!("org.a11y.Bus.GetAddress returned an empty address");
    }
    if address.contains('\r') || address.contains('\n') {
        anyhow::bail!("org.a11y.Bus.GetAddress returned more than one line");
    }
    validate_private_unix_bus_address(address, "AT-SPI")?;
    Ok(address.to_string())
}

#[cfg(target_os = "linux")]
fn validate_private_unix_bus_address(address: &str, label: &str) -> Result<()> {
    // Managed desktop buses are local Unix sockets. Reject alternate D-Bus
    // transports and address lists so compromised metadata or service output
    // cannot redirect desktop applications to a host or network bus.
    // https://dbus.freedesktop.org/doc/dbus-specification.html#addresses
    let endpoint = address
        .strip_prefix("unix:path=")
        .or_else(|| address.strip_prefix("unix:abstract="))
        .and_then(|properties| properties.split(',').next())
        .filter(|endpoint| !endpoint.is_empty());
    if endpoint.is_none()
        || address.contains(';')
        || address.chars().any(char::is_whitespace)
        || address.chars().any(char::is_control)
    {
        anyhow::bail!("{label} bus returned an invalid private Unix D-Bus address");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn format_dbus_send_stderr(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    }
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
        .reliable_output()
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
