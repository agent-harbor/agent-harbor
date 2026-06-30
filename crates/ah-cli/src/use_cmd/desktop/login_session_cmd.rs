// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop login-session` — surface an interactive login through the WebUI.
//!
//! This command orchestrates the pieces needed for a user to complete an
//! interactive login (e.g. signing in to `chatgpt.com`) by viewing and driving
//! the agent's headless desktop session from their browser:
//!
//! 1. Ensure a display session — on a headless host this launches a nested
//!    sway compositor ([`DisplaySession::ensure`]).
//! 2. Launch a login browser (Chromium) into that display, pointed at the
//!    chosen service's login URL and using the agent-owned profile's Chromium
//!    user-data dir, and detach it so it survives independently.
//! 3. Start a [`WayvncProvider`] attached to the same compositor and serve a
//!    noVNC browser client.
//! 4. Persist remote-view state to the file the REST endpoint
//!    (`GET /api/v1/desktop/remote-view`) reads, so the WebUI can surface the
//!    viewer.
//! 5. Block until Ctrl-C, then stop the provider and clear the state file.
//!
//! This is Linux-focused: the nested-compositor + wayvnc path only exists on
//! Linux. On other platforms the command returns a clear error.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_domain_types::remote_view::*;
use anyhow::{Context, Result};
use clap::Args;

use super::remote_view_cmd::{clear_state, save_state};
use super::wayvnc_provider::WayvncProvider;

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
    /// Login URL for this service.
    fn login_url(self) -> &'static str {
        match self {
            LoginService::Chatgpt => "https://chatgpt.com",
            LoginService::Claude => "https://claude.ai",
            LoginService::Gemini => "https://gemini.google.com",
            LoginService::Grok => "https://grok.com",
        }
    }
}

/// Open an interactive login browser in a headless desktop session and surface
/// it through the WebUI remote viewer.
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
    #[arg(long, default_value = "0.0.0.0:5900")]
    pub vnc: String,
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

        // (a) Ensure a display session. On a headless host this launches a
        // nested sway compositor; it must outlive both the browser and the
        // wayvnc host, so we hold the guard for the whole command.
        let display_session = crate::display_session::DisplaySession::ensure()
            .context("Failed to ensure a display session for the login browser")?;

        // Resolve the agent-owned profile and its Chromium user-data dir.
        let profile_dir = resolve_profile_dir(Some(&self.profile))?;
        if !profile_dir.exists() {
            anyhow::bail!(
                "Profile '{}' not found. Create it first with: ah browser-profiles create {}",
                self.profile,
                self.profile
            );
        }
        let user_data_dir = profile_dir.join("browsers").join("chromium");
        std::fs::create_dir_all(user_data_dir.join("Default"))?;

        // (b) Launch the login browser into the display session and detach it so
        // it keeps running independently of this command (which then manages the
        // remote-view host and blocks on Ctrl-C).
        let browser_binary = crate::browser_profiles::commands::find_chromium_binary();
        let mut cmd = std::process::Command::new(&browser_binary);
        cmd.arg(format!("--user-data-dir={}", user_data_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(self.service.login_url())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());

        // Point the browser at the (possibly nested) display and, on headless /
        // GPU-less hosts, force software rendering so Chromium starts.
        for (key, val) in display_session.env_overrides() {
            match val {
                Some(v) => {
                    cmd.env(key, v);
                }
                None => {
                    cmd.env_remove(key);
                }
            }
        }
        for flag in display_session.chromium_flags() {
            cmd.arg(flag);
        }
        detach(&mut cmd);

        let browser_child = cmd.spawn().with_context(|| {
            format!(
                "Failed to launch browser (tried '{browser_binary}'). \
                 Ensure Chromium or Chrome is installed."
            )
        })?;
        let browser_pid = browser_child.id();
        // Detach the handle: the browser is in its own session and we track it by
        // PID; dropping the Child does not kill it.
        std::mem::forget(browser_child);

        // (c) Export the display session's environment into the current process
        // so the WayvncProvider (which reads WAYLAND_DISPLAY / XDG_RUNTIME_DIR
        // from the environment) attaches to the same compositor.
        for (key, val) in display_session.env_overrides() {
            // SAFETY: single-threaded at this point in command execution.
            unsafe {
                match val {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
        ensure_xdg_runtime_dir();

        // A stable identifier for this session's remote-view host.
        let host_id = format!("login-{}-{}", self.profile, std::process::id());

        // (d) Start the wayvnc remote-view host attached to the compositor, and
        // serve a noVNC browser client.
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: self.vnc.clone(),
            host_id,
            access_token: None,
            web_client_url: Some(self.novnc.clone()),
        };

        let mut provider = WayvncProvider::new();
        let status = provider
            .start(&config)
            .map_err(|e| anyhow::anyhow!("Failed to start wayvnc remote-view host: {e}"))?;

        // (e) Persist remote-view state to the same file the REST endpoint reads.
        let pids = provider.pids();
        save_state(&status, &config, &pids).context("Failed to persist remote-view state")?;

        // (f) Print WebUI hints.
        println!("Login session ready for service: {:?}", self.service);
        println!("  Profile:     {}", self.profile);
        println!("  Browser PID: {browser_pid}");
        println!("  VNC bind:    {}", self.vnc);
        println!(
            "  noVNC:       {}  (loopback; reached via the WebUI same-origin /novnc/ proxy)",
            self.novnc
        );
        println!();
        println!("Open the WebUI → /remote-view to view and drive the login.");
        println!("Press Ctrl-C when you have finished logging in to tear down the session.");

        // (g) Block until Ctrl-C, then stop the provider and clear state.
        tokio::signal::ctrl_c().await.context("Failed to listen for Ctrl-C")?;
        println!();
        println!("Shutting down remote-view session...");
        let _ = provider.stop();
        clear_state();
        println!("Done.");

        Ok(())
    }
}

/// Detach a child into its own session so it survives this command's exit.
#[cfg(target_os = "linux")]
fn detach(cmd: &mut std::process::Command) {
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

/// Ensure `XDG_RUNTIME_DIR` is set in the current process environment so wayvnc
/// can locate the compositor's Wayland socket. `DisplaySession::ensure`
/// resolves the same directory (honouring an existing `XDG_RUNTIME_DIR`, else
/// `/run/user/<uid>`) when it creates the socket, so deriving it the same way
/// here keeps the two in agreement.
#[cfg(target_os = "linux")]
fn ensure_xdg_runtime_dir() {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if std::path::Path::new(&dir).is_dir() {
            return;
        }
    }
    let uid = unsafe { libc::getuid() };
    let fallback = format!("/run/user/{uid}");
    if std::path::Path::new(&fallback).is_dir() {
        // SAFETY: single-threaded at this point in command execution.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &fallback) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
