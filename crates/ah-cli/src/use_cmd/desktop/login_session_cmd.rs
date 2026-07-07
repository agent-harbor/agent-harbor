// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop login-session` — surface an interactive login on Linux.
//!
//! This command orchestrates the pieces needed for a user to complete an
//! interactive login (e.g. signing in to `chatgpt.com`) either by using a real
//! browser window on the local desktop or by viewing and driving the agent's
//! headless desktop session from their browser:
//!
//! 1. Ensure a display session — on a headless host this launches a nested
//!    sway compositor ([`DisplaySession::ensure`]).
//! 2. Launch a login browser (Chromium) into that display, pointed at the
//!    chosen service's login URL and using the agent-owned profile's Chromium
//!    user-data dir, and detach it so it survives independently.
//! 3. Start a [`WayvncProvider`] attached to the same compositor and serve a
//!    noVNC browser client.
//! 4. Register the surface in the request-scoped
//!    [`ah_domain_types::login_surface::LoginSurfaceRegistry`], keyed by the
//!    owning `LoginRequest` id, so the WebUI can surface the viewer through the
//!    owner-authorized per-request endpoint and the `/novnc/{id}/` proxy. There
//!    is no global state file (Interactive-Login-Requests M6).
//! 5. Block until login is detected (or Ctrl-C), then stop the provider and
//!    remove the request-scoped registry entry.
//!
//! This is Linux-focused: the nested-compositor + wayvnc path only exists on
//! Linux. On other platforms the command returns a clear error.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use std::time::Duration;

use ah_domain_types::remote_view::*;
use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
#[cfg(target_os = "linux")]
use std::sync::mpsc::{self, Receiver};
#[cfg(target_os = "linux")]
use tokio::process::Command;
#[cfg(target_os = "linux")]
use tokio::time::{sleep, timeout};

use super::wayvnc_provider::WayvncProvider;
#[cfg(target_os = "linux")]
use ah_domain_types::login_surface::LoginSurfaceRegistry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginSessionSurface {
    LocalDesktop,
    RemoteView,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginSessionBrowser {
    EmbeddedAutomation,
    RealChromium,
}

/// AI service whose login page to open in the headless browser.
#[derive(clap::ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoginService {
    /// ChatGPT (`chatgpt.com`).
    #[default]
    Chatgpt,
    /// Claude (`claude.ai`).
    Claude,
    /// Gemini (`gemini.google.com`).
    Gemini,
    /// Grok (`grok.com`).
    Grok,
}

impl LoginService {
    fn display_name(self) -> &'static str {
        match self {
            LoginService::Chatgpt => "chatgpt",
            LoginService::Claude => "claude",
            LoginService::Gemini => "gemini",
            LoginService::Grok => "grok",
        }
    }

    /// Login URL for this service.
    fn login_url(self) -> &'static str {
        match self {
            LoginService::Chatgpt => "https://chatgpt.com",
            LoginService::Claude => "https://claude.ai",
            LoginService::Gemini => "https://gemini.google.com",
            LoginService::Grok => "https://grok.com",
        }
    }

    /// Automation provider identifier passed to the Electron `awaitLogin` RPC.
    fn provider_str(self) -> &'static str {
        match self {
            LoginService::Chatgpt => "chatgpt",
            LoginService::Claude => "claude",
            LoginService::Gemini => "gemini",
            LoginService::Grok => "grok",
        }
    }

    /// The login-surface browser for this service.
    ///
    /// Normative (Interactive-Login-Requests M2): the interactive login surface
    /// is hosted in a **real system Chromium for every provider** — never the
    /// Electron automation browser. The Electron automation profile is
    /// populated afterwards via the credential carry (M4); the human never logs
    /// in through Electron. Callers may still force `Embedded` via
    /// [`LoginBrowserChoice`] as an explicit escape hatch, but the default for
    /// every service is a real Chromium.
    fn login_browser(self) -> LoginSessionBrowser {
        LoginSessionBrowser::RealChromium
    }
}

/// CLI override for which browser the interactive login uses.
#[derive(clap::ValueEnum, Clone, Copy, Debug, Default)]
pub enum LoginBrowserChoice {
    /// Auto-select by provider class (Gemini → real Chromium; others → embedded).
    #[default]
    Auto,
    /// Force a real (non-Electron) Chromium. Needed when a provider's login
    /// routes through an embedded-framework-blocking identity provider — e.g.
    /// Google SSO on ChatGPT's "Continue with Google" (Google rejects Electron).
    RealChromium,
    /// Force the embedded Electron automation browser.
    Embedded,
}

impl LoginBrowserChoice {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn resolve(self, service: LoginService) -> LoginSessionBrowser {
        match self {
            LoginBrowserChoice::Auto => service.login_browser(),
            LoginBrowserChoice::RealChromium => LoginSessionBrowser::RealChromium,
            LoginBrowserChoice::Embedded => LoginSessionBrowser::EmbeddedAutomation,
        }
    }
}

/// Open an interactive login browser on Linux and surface it either locally or
/// through the WebUI remote viewer, depending on runtime detection.
#[derive(Args, Clone, Debug)]
pub struct LoginSessionArgs {
    /// Agent-owned browser profile to log in to.
    #[arg(long, default_value = "default")]
    pub profile: String,

    /// AI service whose login page to open.
    #[arg(long, value_enum, default_value_t = LoginService::Chatgpt)]
    pub service: LoginService,

    /// noVNC web-client bind address (`host:port`).
    ///
    /// Defaults to loopback: the noVNC server is reached only by the in-process
    /// same-origin reverse proxy in `ah-rest-server` (which serves it under
    /// `/novnc/` so the WebUI iframe passes its CSP), so it need not — and for
    /// safety should not — be exposed on an external interface.
    #[arg(long, default_value = "127.0.0.1:6080")]
    pub novnc: String,

    /// VNC server bind address (`host:port`).
    #[arg(long, default_value = "127.0.0.1:5900")]
    pub vnc: String,

    /// Override which browser the interactive login uses. `auto` selects by
    /// provider class (Gemini → real Chromium; others → embedded Electron). Use
    /// `real-chromium` when a provider's login routes through Google SSO / another
    /// identity provider that blocks embedded frameworks (e.g. ChatGPT "Continue
    /// with Google") — the embedded Electron browser is rejected there.
    #[arg(long, value_enum, default_value_t = LoginBrowserChoice::Auto)]
    pub browser: LoginBrowserChoice,

    /// The owning `LoginRequest` id. When set, the login surface is registered
    /// in the request-scoped surface registry (keyed by this id) and its
    /// lifetime is tied to the request rather than any clock. When omitted, the
    /// legacy ad-hoc global remote-view state is used.
    #[arg(long)]
    pub request_id: Option<String>,
}

impl LoginSessionArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            anyhow::bail!(
                "`ah desktop login-session` is only supported on Linux: it relies on a \
                 nested wlroots (sway) compositor + wayvnc, which are Linux-only."
            );
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(self) -> Result<()> {
        use agent_browser_profiles::resolve_profile_dir;

        // Resolve the agent-owned profile and its Chromium user-data dir.
        let profile_dir = resolve_profile_dir(Some(&self.profile))?;
        if !profile_dir.exists() {
            anyhow::bail!(
                "Profile '{}' not found. Create it first with: ah browser-profiles create {}",
                self.profile,
                self.profile
            );
        }
        let surface = crate::display_session::LinuxLocalDesktopDetector::detect().login_surface();
        let surface = match surface {
            crate::display_session::LinuxLoginSurface::LocalDesktop => {
                LoginSessionSurface::LocalDesktop
            }
            crate::display_session::LinuxLoginSurface::RemoteView => {
                LoginSessionSurface::RemoteView
            }
        };
        run_login_session_with_profile_dir(
            profile_dir,
            self.service,
            self.browser.resolve(self.service),
            surface,
            &self.novnc,
            &self.vnc,
            self.request_id.clone(),
        )
        .await
    }
}

#[cfg(target_os = "linux")]
pub(crate) async fn run_login_session_with_profile_dir(
    profile_dir: std::path::PathBuf,
    service: LoginService,
    browser: LoginSessionBrowser,
    surface: LoginSessionSurface,
    novnc: &str,
    vnc: &str,
    request_id: Option<String>,
) -> Result<()> {
    let _managed_chromium_dir = ensure_managed_chromium_user_data_dir(&profile_dir)?;

    let profile_name = profile_dir
        .file_name()
        .map(|segment| segment.to_string_lossy().into_owned())
        .ok_or_else(|| {
            anyhow::anyhow!("cannot derive profile name from {}", profile_dir.display())
        })?;

    match surface {
        LoginSessionSurface::LocalDesktop => {
            println!(
                "Login session ready for service: {}",
                service.display_name()
            );
            println!("  Profile:     {}", profile_name);
            println!();
            match browser {
                LoginSessionBrowser::EmbeddedAutomation => {
                    println!("An interactive login window will open in the Electron host on");
                    println!("this machine's desktop session.");
                }
                LoginSessionBrowser::RealChromium => {
                    println!("A real Chromium login window will open on this machine's desktop");
                    println!("session so OAuth-gated providers can authenticate there.");
                }
            }
            println!("Complete the login there. This exits automatically once login is");
            println!("detected (Ctrl-C to abort).");
            run_visible_login(profile_dir, service, browser).await
        }
        LoginSessionSurface::RemoteView => {
            assert_loopback_endpoint(novnc, "noVNC")?;
            assert_loopback_endpoint(vnc, "VNC")?;

            // Ensure a display session. On a headless host this launches a
            // nested sway compositor; it must outlive both the browser and the
            // wayvnc host, so we hold the guard for the whole command.
            let display_session = crate::display_session::DisplaySession::ensure()
                .context("Failed to ensure a display session for the login browser")?;

            let wayland_display = display_session_wayland_display(&display_session)?;
            let xdg_runtime_dir = resolved_xdg_runtime_dir();

            let host_id = format!("login-{}-{}", profile_name, std::process::id());
            let config = RemoteViewConfig {
                provider: RemoteViewProvider::Wayvnc,
                server_endpoint: vnc.to_string(),
                host_id,
                access_token: None,
                web_client_url: Some(novnc.to_string()),
            };

            let mut provider =
                WayvncProvider::new().with_session_env(wayland_display, xdg_runtime_dir);
            let status = provider
                .start(&config)
                .map_err(|e| anyhow!("Failed to start wayvnc remote-view host: {e}"))?;

            let pids = provider.pids();

            // The login surface is owned by a durable LoginRequest and persisted
            // ONLY in the request-scoped surface registry, keyed by the request
            // id (Interactive-Login-Requests M6 — no global state file). The
            // record carries no timeout: its lifetime is the request lifetime,
            // torn down only on a terminal transition. Without a request id the
            // surface is not registered anywhere, so it is never globally
            // reachable.
            if let Some(request_id) = request_id.as_deref() {
                if let Err(error) = super::remote_view_cmd::register_surface(
                    request_id,
                    service.provider_str(),
                    &status,
                    &config,
                    &pids,
                ) {
                    let _ = provider.stop();
                    return Err(error).context("Failed to register request-scoped login surface");
                }
            }

            println!(
                "Login session ready for service: {}",
                service.display_name()
            );
            println!("  Profile:     {}", profile_name);
            println!("  VNC bind:    {}  (loopback only)", vnc);
            println!(
                "  noVNC:       {}  (loopback; reached via the WebUI same-origin /novnc/ proxy)",
                novnc
            );
            println!();
            println!("Open the WebUI → /remote-view to view and complete the login.");
            match browser {
                LoginSessionBrowser::EmbeddedAutomation => {
                    println!(
                        "The Agent Harbor automation browser is shown; log in there — it uses the"
                    );
                }
                LoginSessionBrowser::RealChromium => {
                    println!(
                        "A real Chromium window is shown there for OAuth-gated login — it uses the"
                    );
                }
            }
            println!("same profile the agent drives, so no cookie transfer is needed. This exits");
            println!("automatically once login is detected (Ctrl-C to abort).");

            let outcome =
                run_visible_login_with_display(profile_dir, service, browser, display_session)
                    .await;

            println!("Shutting down remote-view session...");
            let _ = provider.stop();
            if let Some(request_id) = request_id.as_deref() {
                let _ = LoginSurfaceRegistry::new().remove(request_id);
            }
            println!("Done.");

            outcome
        }
    }
}

#[cfg(target_os = "linux")]
async fn run_visible_login(
    profile_dir: std::path::PathBuf,
    service: LoginService,
    browser: LoginSessionBrowser,
) -> Result<()> {
    let display_session = crate::display_session::DisplaySession::ensure()
        .context("Failed to ensure a display session for the login browser")?;
    run_visible_login_with_display(profile_dir, service, browser, display_session).await
}

#[cfg(target_os = "linux")]
async fn run_visible_login_with_display(
    profile_dir: std::path::PathBuf,
    service: LoginService,
    browser: LoginSessionBrowser,
    display_session: crate::display_session::DisplaySession,
) -> Result<()> {
    match browser {
        LoginSessionBrowser::EmbeddedAutomation => {
            run_embedded_login_with_display(profile_dir, service, display_session).await
        }
        LoginSessionBrowser::RealChromium => {
            run_real_chromium_login_with_display(profile_dir, service, display_session).await
        }
    }
}

#[cfg(target_os = "linux")]
async fn run_embedded_login_with_display(
    profile_dir: std::path::PathBuf,
    service: LoginService,
    display_session: crate::display_session::DisplaySession,
) -> Result<()> {
    let provider_str = service.provider_str().to_string();
    let profile_root = profile_dir.clone();
    // No clock-based bound: the login window's lifetime is the request
    // lifetime. `Duration::ZERO` means "wait until login is detected or the
    // session is torn down" (see `ElectronRpcClient::call_await_login`).
    let login_timeout = Duration::ZERO;
    let (pid_tx, pid_rx) = mpsc::sync_channel(1);
    let login = tokio::task::spawn_blocking(move || -> Result<String> {
        let electron_config = ah_core::find_electron_for_automation()
            .map_err(|e| anyhow!("Could not find Electron for automation: {e}"))?;
        let mut client = crate::cloud_coding::ElectronRpcClient::spawn(
            &electron_config,
            &profile_root,
            &display_session,
        )?;
        let _ = pid_tx.send(client.process_id());
        client.wait_for_ready(std::time::Duration::from_secs(120))?;
        let result = client.call_await_login(&provider_str, &profile_root, login_timeout);
        let _ = client.shutdown();
        let resp = result?;
        Ok(match resp.username {
            Some(u) if resp.status == "authenticated" => format!("authenticated as {u}"),
            _ => resp.status,
        })
    });
    tokio::pin!(login);

    tokio::select! {
        r = &mut login => match r {
            Ok(Ok(msg)) => {
                println!("\nLogin result: {msg}");
                Ok(())
            }
            Ok(Err(error)) => {
                eprintln!("\nLogin error: {error}");
                Err(error)
            }
            Err(error) => {
                eprintln!("\nLogin task join error: {error}");
                Err(anyhow!("login task join error: {error}"))
            }
        },
        _ = tokio::signal::ctrl_c() => {
            let login_host_pid = take_spawned_login_host_pid(&pid_rx);
            if let Some(pid) = login_host_pid {
                signal_login_host_process_group(pid, libc::SIGTERM);
            }
            if timeout(Duration::from_secs(5), &mut login).await.is_err() {
                if let Some(pid) = login_host_pid {
                    signal_login_host_process_group(pid, libc::SIGKILL);
                    let _ = timeout(Duration::from_secs(1), &mut login).await;
                }
            }
            println!("\nAborted by user.");
            Err(anyhow!("login session aborted by user"))
        }
    }
}

#[cfg(target_os = "linux")]
fn take_spawned_login_host_pid(pid_rx: &Receiver<u32>) -> Option<u32> {
    pid_rx.try_recv().ok()
}

#[cfg(target_os = "linux")]
fn signal_login_host_process_group(pid: u32, signal: libc::c_int) {
    // The Electron RPC host runs in its own process group so an abort can tear
    // down the whole browser subtree instead of leaving helper processes behind.
    let _ = unsafe { libc::killpg(pid as libc::pid_t, signal) };
}

#[cfg(target_os = "linux")]
async fn run_real_chromium_login_with_display(
    profile_dir: std::path::PathBuf,
    service: LoginService,
    display_session: crate::display_session::DisplaySession,
) -> Result<()> {
    let user_data_dir = ensure_managed_chromium_user_data_dir(&profile_dir)?;

    let browser_binary = crate::browser_profiles::commands::find_chromium_binary();
    let mut child = real_chromium_command(&browser_binary, &user_data_dir, service, &display_session)
        .spawn()
        .with_context(|| {
            format!(
                "Failed to launch real Chromium login browser (tried '{}'). Ensure a Chromium-family browser is installed.",
                browser_binary
            )
        })?;

    let provider = service_to_chat_service(service);

    loop {
        let verify_display_session = display_session.detached_child_env();
        let verify_outcome = tokio::task::spawn_blocking({
            let profile_dir = profile_dir.clone();
            move || {
                crate::cloud_coding::verify_chat_service_login_with_display_session(
                    provider,
                    &profile_dir,
                    Some(&verify_display_session),
                )
            }
        })
        .await
        .context("real-browser login verification task join failed")?;

        match verify_outcome {
            Ok(status) if status.authenticated => {
                if child.try_wait()?.is_none() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                let summary = match status.username {
                    Some(username) => format!("authenticated as {username}"),
                    None => "authenticated".to_string(),
                };
                println!("\nLogin result: {summary}");
                return Ok(());
            }
            Ok(_) => {}
            Err(err) => {
                // A transient verification failure — e.g. the automation Electron was
                // slow to launch under load and the `verifyLoginStatus` RPC exceeded
                // its deadline — must NOT tear down the interactive session: the human
                // may still be completing the login. Log and retry on the next poll.
                eprintln!("(login-status check failed, will retry: {err:#})");
            }
        }

        if let Some(exit_status) = child.try_wait()? {
            bail!(
                "real Chromium login window exited before authentication was detected (status={exit_status})"
            );
        }

        tokio::select! {
            _ = sleep(Duration::from_secs(3)) => {}
            _ = tokio::signal::ctrl_c() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                println!("\nAborted by user.");
                return Err(anyhow!("login session aborted by user"));
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn real_chromium_command(
    browser_binary: &str,
    user_data_dir: &std::path::Path,
    service: LoginService,
    display_session: &crate::display_session::DisplaySession,
) -> Command {
    let mut command = Command::new(browser_binary);
    command
        .arg(format!("--user-data-dir={}", user_data_dir.display()))
        .arg("--password-store=basic")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--new-window");
    for flag in display_session.chromium_flags() {
        command.arg(flag);
    }
    for (key, value) in display_session.env_overrides() {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    command.arg(service.login_url());
    command
}

#[cfg(target_os = "linux")]
fn service_to_chat_service(service: LoginService) -> crate::cloud_coding::ChatService {
    match service {
        LoginService::Chatgpt => crate::cloud_coding::ChatService::ChatGpt,
        LoginService::Claude => crate::cloud_coding::ChatService::Claude,
        LoginService::Gemini => crate::cloud_coding::ChatService::Gemini,
        LoginService::Grok => crate::cloud_coding::ChatService::Grok,
    }
}

#[cfg(target_os = "linux")]
fn ensure_managed_chromium_user_data_dir(
    profile_dir: &std::path::Path,
) -> Result<std::path::PathBuf> {
    let profile_metadata = std::fs::symlink_metadata(profile_dir).with_context(|| {
        format!(
            "failed to inspect managed profile directory {}",
            profile_dir.display()
        )
    })?;
    if profile_metadata.file_type().is_symlink() {
        bail!(
            "managed profile directory must not resolve through a symbolic link: {}",
            profile_dir.display()
        );
    }
    if !profile_metadata.is_dir() {
        bail!(
            "managed profile path must be a directory: {}",
            profile_dir.display()
        );
    }

    let managed_root = std::fs::canonicalize(profile_dir)
        .with_context(|| format!("failed to canonicalize {}", profile_dir.display()))?;
    tighten_private_directory_permissions(&managed_root)?;
    let browsers_dir = ensure_managed_profile_child(&managed_root, "browsers")?;
    let chromium_dir = ensure_managed_profile_child(&browsers_dir, "chromium")?;
    let _default_dir = ensure_managed_profile_child(&chromium_dir, "Default")?;
    Ok(chromium_dir)
}

#[cfg(target_os = "linux")]
fn ensure_managed_profile_child(
    parent_dir: &std::path::Path,
    child_name: &str,
) -> Result<std::path::PathBuf> {
    let child_path = parent_dir.join(child_name);
    if child_path.exists() {
        let metadata = std::fs::symlink_metadata(&child_path)
            .with_context(|| format!("failed to inspect {}", child_path.display()))?;
        if metadata.file_type().is_symlink() {
            bail!("{child_name} directory must not resolve through a symbolic link");
        }
        if !metadata.is_dir() {
            bail!("{child_name} path must be a directory inside the managed profile");
        }
    } else {
        std::fs::create_dir(&child_path)
            .with_context(|| format!("failed to create {}", child_path.display()))?;
    }
    tighten_private_directory_permissions(&child_path)?;

    let real_child = std::fs::canonicalize(&child_path)
        .with_context(|| format!("failed to canonicalize {}", child_path.display()))?;
    ensure_path_within(parent_dir, &real_child, &format!("{child_name} directory"))?;
    Ok(child_path)
}

#[cfg(target_os = "linux")]
fn tighten_private_directory_permissions(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(path)
        .with_context(|| format!("failed to inspect private directory {}", path.display()))?;
    if !metadata.is_dir() {
        bail!(
            "private directory path must be a directory: {}",
            path.display()
        );
    }

    let mut permissions = metadata.permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(path, permissions).with_context(|| {
        format!(
            "failed to restrict managed browser directory permissions for {}",
            path.display()
        )
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn ensure_path_within(
    base_dir: &std::path::Path,
    candidate_path: &std::path::Path,
    label: &str,
) -> Result<()> {
    let relative = candidate_path
        .strip_prefix(base_dir)
        .map_err(|_| anyhow!("{label} must stay inside the managed profile directory"))?;
    if relative
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        bail!("{label} must stay inside the managed profile directory");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn display_session_wayland_display(
    display_session: &crate::display_session::DisplaySession,
) -> Result<String> {
    display_session
        .env_overrides()
        .into_iter()
        .find_map(|(key, value)| (key == "WAYLAND_DISPLAY").then_some(value))
        .flatten()
        .or_else(|| std::env::var("WAYLAND_DISPLAY").ok())
        .ok_or_else(|| anyhow!("display session did not expose a Wayland display"))
}

/// Resolve the runtime directory used by the nested compositor without
/// mutating the process-global environment.
#[cfg(target_os = "linux")]
fn resolved_xdg_runtime_dir() -> Option<String> {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if std::path::Path::new(&dir).is_dir() {
            return Some(dir);
        }
    }
    let uid = unsafe { libc::getuid() };
    let fallback = format!("/run/user/{uid}");
    if std::path::Path::new(&fallback).is_dir() {
        return Some(fallback);
    }
    None
}

#[cfg(target_os = "linux")]
fn assert_loopback_endpoint(endpoint: &str, label: &str) -> Result<()> {
    let (host, port) = endpoint
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("{label} endpoint must include an explicit host:port pair"))?;
    if host.is_empty() {
        bail!("{label} endpoint host may not be empty");
    }
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| anyhow!("{label} endpoint must use a valid non-zero TCP port"))?;
    if matches!(host, "127.0.0.1" | "::1" | "[::1]") {
        let _ = port;
        return Ok(());
    }
    bail!("{label} endpoint must bind to loopback for login sessions; got {endpoint}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[cfg(target_os = "linux")]
    use std::sync::mpsc;
    #[cfg(target_os = "linux")]
    use tempfile::TempDir;

    #[derive(Parser)]
    struct LoginSessionArgsCli {
        #[command(flatten)]
        args: LoginSessionArgs,
    }

    #[test]
    fn login_urls_map_to_expected_services() {
        assert_eq!(LoginService::Chatgpt.login_url(), "https://chatgpt.com");
        assert_eq!(LoginService::Claude.login_url(), "https://claude.ai");
        assert_eq!(
            LoginService::Gemini.login_url(),
            "https://gemini.google.com"
        );
        assert_eq!(LoginService::Grok.login_url(), "https://grok.com");
    }

    #[test]
    fn default_service_is_chatgpt() {
        assert_eq!(LoginService::default(), LoginService::Chatgpt);
    }

    #[test]
    fn every_provider_login_surface_uses_real_chromium() {
        // Normative (M2): the login surface is a real system Chromium for
        // EVERY provider — never the Electron automation browser.
        for service in [
            LoginService::Chatgpt,
            LoginService::Claude,
            LoginService::Gemini,
            LoginService::Grok,
        ] {
            assert_eq!(
                service.login_browser(),
                LoginSessionBrowser::RealChromium,
                "{service:?} login surface must use real Chromium"
            );
        }
    }

    #[test]
    fn provider_strings_match_automation_rpc_provider_ids() {
        assert_eq!(LoginService::Chatgpt.provider_str(), "chatgpt");
        assert_eq!(LoginService::Claude.provider_str(), "claude");
        assert_eq!(LoginService::Gemini.provider_str(), "gemini");
        assert_eq!(LoginService::Grok.provider_str(), "grok");
        assert_eq!(LoginService::Chatgpt.display_name(), "chatgpt");
        assert_eq!(LoginService::Claude.display_name(), "claude");
        assert_eq!(LoginService::Gemini.display_name(), "gemini");
        assert_eq!(LoginService::Grok.display_name(), "grok");
    }

    #[test]
    fn login_session_defaults_keep_remote_view_on_loopback() {
        let args = LoginSessionArgsCli::parse_from(["login-session"]).args;
        assert_eq!(args.novnc, "127.0.0.1:6080");
        assert_eq!(args.vnc, "127.0.0.1:5900");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn login_session_rejects_non_loopback_vnc_bindings() {
        let err = assert_loopback_endpoint("0.0.0.0:5900", "VNC").expect_err("must reject");
        assert!(err.to_string().contains("loopback"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn login_session_rejects_invalid_ports() {
        let err = assert_loopback_endpoint("127.0.0.1:not-a-port", "VNC")
            .expect_err("must reject invalid ports");
        assert!(err.to_string().contains("valid non-zero TCP port"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn login_session_accepts_all_supported_loopback_hosts() {
        for endpoint in ["127.0.0.1:5900", "::1:5900", "[::1]:5900"] {
            assert_loopback_endpoint(endpoint, "VNC")
                .unwrap_or_else(|error| panic!("{endpoint} should be accepted: {error}"));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn login_session_rejects_hostname_based_loopback_aliases() {
        let err = assert_loopback_endpoint("localhost:5900", "VNC")
            .expect_err("must reject hostname-based loopback aliases");
        assert!(err.to_string().contains("loopback"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn login_session_rejects_missing_or_empty_hosts() {
        for endpoint in ["5900", ":5900"] {
            let err = assert_loopback_endpoint(endpoint, "VNC").expect_err("must reject");
            assert!(
                err.to_string().contains("host"),
                "unexpected error for {endpoint}: {err}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn real_chromium_command_uses_profile_display_and_service_url() {
        let display_session =
            crate::display_session::DisplaySession::for_test_wayland("wayland-test-7");
        let user_data_dir =
            std::path::Path::new("/tmp/agent-browser-profiles/default/browsers/chromium");
        let command = real_chromium_command(
            "/usr/bin/chromium",
            user_data_dir,
            LoginService::Gemini,
            &display_session,
        );

        assert_eq!(command.as_std().get_program(), "/usr/bin/chromium");
        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(args.contains(&format!("--user-data-dir={}", user_data_dir.display())));
        assert!(args.contains(&"--password-store=basic".to_string()));
        assert!(args.contains(&"--no-first-run".to_string()));
        assert!(args.contains(&"--no-default-browser-check".to_string()));
        assert!(args.contains(&"--new-window".to_string()));
        assert!(args.contains(&"--ozone-platform=wayland".to_string()));
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://gemini.google.com")
        );

        let envs = command
            .as_std()
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            envs.get("WAYLAND_DISPLAY"),
            Some(&Some("wayland-test-7".to_string()))
        );
        assert_eq!(
            envs.get("XDG_SESSION_TYPE"),
            Some(&Some("wayland".to_string()))
        );
        assert_eq!(envs.get("DISPLAY"), Some(&None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn display_session_wayland_display_prefers_session_override() {
        let display_session =
            crate::display_session::DisplaySession::for_test_wayland("wayland-test-9");

        let wayland_display =
            display_session_wayland_display(&display_session).expect("wayland display");

        assert_eq!(wayland_display, "wayland-test-9");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_rejects_symlinked_browsers_dir() {
        let tempdir = TempDir::new().expect("tempdir");
        let profile_dir = tempdir.path().join("profile");
        let outside_dir = tempdir.path().join("outside");
        std::fs::create_dir_all(&profile_dir).expect("profile dir");
        std::fs::create_dir_all(&outside_dir).expect("outside dir");
        std::os::unix::fs::symlink(&outside_dir, profile_dir.join("browsers")).expect("symlink");

        let error =
            ensure_managed_chromium_user_data_dir(&profile_dir).expect_err("must reject symlink");
        assert!(error.to_string().contains("symbolic link"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_rejects_symlinked_profile_dir() {
        let tempdir = TempDir::new().expect("tempdir");
        let real_profile_dir = tempdir.path().join("real-profile");
        let symlink_profile_dir = tempdir.path().join("profile");
        std::fs::create_dir_all(&real_profile_dir).expect("real profile dir");
        std::os::unix::fs::symlink(&real_profile_dir, &symlink_profile_dir).expect("symlink");

        let error = ensure_managed_chromium_user_data_dir(&symlink_profile_dir)
            .expect_err("must reject symlinked profile dir");
        assert!(error.to_string().contains("symbolic link"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_rejects_symlinked_chromium_dir() {
        let tempdir = TempDir::new().expect("tempdir");
        let profile_dir = tempdir.path().join("profile");
        let outside_dir = tempdir.path().join("outside");
        std::fs::create_dir_all(profile_dir.join("browsers")).expect("browsers dir");
        std::fs::create_dir_all(&outside_dir).expect("outside dir");
        std::os::unix::fs::symlink(&outside_dir, profile_dir.join("browsers").join("chromium"))
            .expect("symlink");

        let error =
            ensure_managed_chromium_user_data_dir(&profile_dir).expect_err("must reject symlink");
        assert!(error.to_string().contains("symbolic link"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_rejects_non_directory_profile_path() {
        let tempdir = TempDir::new().expect("tempdir");
        let profile_path = tempdir.path().join("profile");
        std::fs::write(&profile_path, "not a directory").expect("profile file");

        let error =
            ensure_managed_chromium_user_data_dir(&profile_path).expect_err("must reject file");
        assert!(error.to_string().contains("must be a directory"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_rejects_non_directory_browsers_path() {
        let tempdir = TempDir::new().expect("tempdir");
        let profile_dir = tempdir.path().join("profile");
        std::fs::create_dir_all(&profile_dir).expect("profile dir");
        std::fs::write(profile_dir.join("browsers"), "not a directory").expect("browsers file");

        let error =
            ensure_managed_chromium_user_data_dir(&profile_dir).expect_err("must reject file");
        assert!(error.to_string().contains("directory inside the managed profile"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_rejects_symlinked_default_dir() {
        let tempdir = TempDir::new().expect("tempdir");
        let profile_dir = tempdir.path().join("profile");
        let outside_dir = tempdir.path().join("outside");
        std::fs::create_dir_all(profile_dir.join("browsers").join("chromium"))
            .expect("chromium dir");
        std::fs::create_dir_all(&outside_dir).expect("outside dir");
        std::os::unix::fs::symlink(
            &outside_dir,
            profile_dir.join("browsers").join("chromium").join("Default"),
        )
        .expect("symlink");

        let error =
            ensure_managed_chromium_user_data_dir(&profile_dir).expect_err("must reject symlink");
        assert!(error.to_string().contains("symbolic link"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_creates_expected_directory_tree() {
        let tempdir = TempDir::new().expect("tempdir");
        let profile_dir = tempdir.path().join("profile");
        std::fs::create_dir_all(&profile_dir).expect("profile dir");

        let chromium_dir =
            ensure_managed_chromium_user_data_dir(&profile_dir).expect("must create directories");

        assert_eq!(chromium_dir, profile_dir.join("browsers").join("chromium"));
        assert!(profile_dir.join("browsers").is_dir());
        assert!(chromium_dir.is_dir());
        assert!(chromium_dir.join("Default").is_dir());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_restricts_new_directory_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let tempdir = TempDir::new().expect("tempdir");
        let profile_dir = tempdir.path().join("profile");
        std::fs::create_dir_all(&profile_dir).expect("profile dir");

        let chromium_dir =
            ensure_managed_chromium_user_data_dir(&profile_dir).expect("must create directories");
        let browsers_dir = profile_dir.join("browsers");

        assert_eq!(
            std::fs::metadata(&profile_dir).expect("profile metadata").permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&browsers_dir)
                .expect("browsers metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&chromium_dir)
                .expect("chromium metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(chromium_dir.join("Default"))
                .expect("default metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_chromium_profile_dir_restricts_existing_directory_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let tempdir = TempDir::new().expect("tempdir");
        let profile_dir = tempdir.path().join("profile");
        let browsers_dir = profile_dir.join("browsers");
        let chromium_dir = browsers_dir.join("chromium");
        let default_dir = chromium_dir.join("Default");
        std::fs::create_dir_all(&default_dir).expect("directory tree");

        for dir in [&profile_dir, &browsers_dir, &chromium_dir, &default_dir] {
            let mut permissions = std::fs::metadata(dir).expect("metadata").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(dir, permissions).expect("set broad permissions");
        }

        let ensured_chromium_dir = ensure_managed_chromium_user_data_dir(&profile_dir)
            .expect("must tighten existing directories");

        assert_eq!(ensured_chromium_dir, chromium_dir);
        for dir in [
            &profile_dir,
            &browsers_dir,
            &ensured_chromium_dir,
            &default_dir,
        ] {
            assert_eq!(
                std::fs::metadata(dir).expect("metadata").permissions().mode() & 0o777,
                0o700,
                "{} should be private",
                dir.display()
            );
        }
    }

    #[test]
    fn login_session_request_id_defaults_to_none_and_parses() {
        let args = LoginSessionArgsCli::parse_from(["login-session"]).args;
        assert_eq!(args.request_id, None);
        let args = LoginSessionArgsCli::parse_from(["login-session", "--request-id", "1234"]).args;
        assert_eq!(args.request_id.as_deref(), Some("1234"));
    }

    /// e2e_desktop_login_session_uses_login_request
    ///
    /// `ah desktop login-session` drives its login surface through the durable,
    /// request-scoped `LoginSurfaceRegistry` keyed by the owning `LoginRequest`
    /// id — with NO global `ah-remote-view-state.json` and NO
    /// `AH_LOGIN_TIMEOUT_SECS` clock. The surface is registered while the request
    /// is live and torn down on the terminal transition, yielding its owned pids.
    #[test]
    #[serial_test::serial(login_surface_registry)]
    fn e2e_desktop_login_session_uses_login_request() {
        use ah_domain_types::login_surface::{
            LoginSurfaceKind, LoginSurfaceRegistry, LoginSurfaceTransition,
        };

        let temp_dir = tempfile::tempdir().expect("tempdir");
        let prev_registry = std::env::var_os("AH_LOGIN_SURFACE_REGISTRY_DIR");
        unsafe {
            std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", temp_dir.path());
        }

        let request_id = "req-login-session";
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: "127.0.0.1:5900".into(),
            host_id: "login-session-e2e".into(),
            access_token: None,
            web_client_url: Some("127.0.0.1:6080".into()),
        };
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 0,
            host_pid: Some(std::process::id()),
        };

        // The login flow persists the surface ONLY through the request-scoped
        // registry helper the command uses.
        crate::use_cmd::desktop::remote_view_cmd::register_surface(
            request_id,
            "chatgpt",
            &status,
            &config,
            &[std::process::id()],
        )
        .expect("register request-scoped surface");

        let registry = LoginSurfaceRegistry::new();
        let record = registry.get(request_id).expect("surface keyed by request id");
        assert_eq!(record.request_id, request_id);
        assert_eq!(record.provider, "chatgpt");
        assert_eq!(record.kind, LoginSurfaceKind::RemoteView);

        // The record carries no clock-based teardown field: lifetime = request
        // lifetime, and there is no AH_LOGIN_TIMEOUT_SECS governing it.
        let json = serde_json::to_string(&record).unwrap();
        assert!(
            !json.to_lowercase().contains("timeout") && !json.to_lowercase().contains("expir"),
            "surface record must not carry a clock-based teardown field: {json}"
        );
        assert!(
            std::env::var_os("AH_LOGIN_TIMEOUT_SECS").is_none(),
            "the login surface lifetime is the request lifetime, not a timeout clock"
        );

        // Terminal transition (request Completed) tears the surface down and
        // yields the owned host pids for signalling.
        let torn = registry
            .on_transition(request_id, LoginSurfaceTransition::Completed)
            .expect("teardown on terminal transition");
        assert_eq!(torn, vec![std::process::id()]);
        assert!(
            registry.get(request_id).is_none(),
            "surface removed on completion"
        );

        unsafe {
            match prev_registry {
                Some(v) => std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", v),
                None => std::env::remove_var("AH_LOGIN_SURFACE_REGISTRY_DIR"),
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn take_spawned_login_host_pid_consumes_available_pid() {
        let (pid_tx, pid_rx) = mpsc::sync_channel(1);
        pid_tx.send(4242).expect("pid should be sent");

        assert_eq!(take_spawned_login_host_pid(&pid_rx), Some(4242));
        assert_eq!(take_spawned_login_host_pid(&pid_rx), None);
    }
}
