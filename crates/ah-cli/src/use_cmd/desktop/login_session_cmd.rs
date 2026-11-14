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
//! 4. Register the surface in the request-id-keyed login surface registry
//!    (Interactive-Login-Requests M2), keyed by the owning `LoginRequest` id (or
//!    a stable per-invocation id for a standalone call). The WebUI Inbox login
//!    card reaches it through the request-scoped, owner-authorized
//!    `/novnc/{request_id}/…` proxy — there is no global remote-view session.
//! 5. Block until login is detected (or Ctrl-C), then stop the provider and tear
//!    down the request's surface entry.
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
use url::Url;

use super::wayvnc_provider::WayvncProvider;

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

    fn login_browser(self) -> LoginSessionBrowser {
        match self {
            LoginService::Gemini => LoginSessionBrowser::RealChromium,
            LoginService::Chatgpt | LoginService::Claude | LoginService::Grok => {
                LoginSessionBrowser::EmbeddedAutomation
            }
        }
    }
}

/// The interactive-login destination. Either one of the built-in AI
/// [`LoginService`]s — which carry a fixed login URL and an automation
/// `provider_str` for the Electron `awaitLogin` auto-detection path — or an
/// arbitrary user-supplied `--url` (e.g. a bank). A custom URL has no provider
/// to auto-detect, so it always opens in a real system Chromium (never the
/// Electron automation browser, which OAuth/bank login pages reject) and uses a
/// manual completion signal.
#[derive(Clone, Debug)]
pub(crate) enum LoginTarget {
    /// A built-in AI service login (ChatGPT / Claude / Gemini / Grok).
    Service(LoginService),
    /// An arbitrary login URL supplied via `--url`.
    Url(Url),
}

impl LoginTarget {
    /// Human-facing label for the login being surfaced. For a custom URL this is
    /// the host (falling back to the full URL when there is no host component).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn display_name(&self) -> String {
        match self {
            LoginTarget::Service(service) => service.display_name().to_string(),
            LoginTarget::Url(url) => url.host_str().unwrap_or_else(|| url.as_str()).to_string(),
        }
    }

    /// The URL opened in the login browser.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn login_url(&self) -> String {
        match self {
            LoginTarget::Service(service) => service.login_url().to_string(),
            LoginTarget::Url(url) => url.to_string(),
        }
    }

    /// The provider label recorded on the surface registry entry. A custom URL
    /// has no automation provider — the login engine is a real system Chromium
    /// regardless of this value ([`ah_domain_types::login_surface::LoginSurfaceEngine::for_provider`]
    /// ignores it), so `"custom"` is a stable placeholder for a bare URL login.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn provider_label(&self) -> &str {
        match self {
            LoginTarget::Service(service) => service.provider_str(),
            LoginTarget::Url(_) => "custom",
        }
    }

    /// Resolve the login browser engine for this target, honouring the CLI
    /// `--browser` override. A built-in service keeps the exact existing
    /// [`LoginBrowserChoice::resolve`] behaviour. A custom `--url` ALWAYS
    /// resolves to a real system Chromium: an arbitrary site (a bank) has no
    /// `provider_str` for the Electron `awaitLogin` auto-detection path, and
    /// OAuth/bank login pages reject the embedded Electron user agent.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn resolve_browser(&self, choice: LoginBrowserChoice) -> LoginSessionBrowser {
        match self {
            LoginTarget::Service(service) => choice.resolve(*service),
            LoginTarget::Url(_) => LoginSessionBrowser::RealChromium,
        }
    }
}

/// Parse and validate a `--url` value. Rejects a non-URL string (a bare host
/// with no scheme is a relative URL and fails here) and any non-HTTP(S) scheme,
/// so `--url` can only point at a web login surface.
fn parse_login_url(raw: &str) -> std::result::Result<Url, String> {
    let url = Url::parse(raw).map_err(|error| format!("invalid --url '{raw}': {error}"))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(format!(
            "--url must use an http or https scheme; got '{other}' in '{raw}'"
        )),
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

    /// Arbitrary login URL to open instead of a built-in `--service` (e.g. a
    /// bank). When set this takes precedence over `--service` (which becomes
    /// irrelevant) and always opens in a real system Chromium under the remote
    /// viewer — an arbitrary site has no automation provider to auto-detect, and
    /// OAuth/bank pages reject the embedded Electron browser. Completion is
    /// manual: close the login window when done (the session persists in the
    /// profile), or Ctrl-C to abort. Must be an `http`/`https` URL.
    #[arg(long, value_parser = parse_login_url)]
    pub url: Option<Url>,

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

    /// The owning `LoginRequest` id (Interactive-Login-Requests M2). When set,
    /// the surface is keyed by this id in the request-id-keyed surface registry
    /// (replacing the single global remote-view state), and reached through the
    /// request-scoped `/novnc/{request_id}/…` proxy. Absent for a standalone
    /// invocation, which gets a stable per-process registry key instead.
    #[arg(long)]
    pub request_id: Option<String>,

    /// The identity permitted to drive the surface (the request owner). When
    /// set, the request-scoped `/novnc/` proxy rejects any other caller. Absent
    /// applies no owner check (single-user local dev).
    #[arg(long)]
    pub owner: Option<String>,

    /// Host the surface of an **approval request** (APR-AREQ3 of
    /// `specs/Interactive-Login-Requests.md`) instead of a login: a real
    /// Chromium on `--url`, whose window carries the application identity
    /// `ah-approval-surface-<request id>` (so no screen capture ever records
    /// it), and whose loopback DevTools port is written to the request's
    /// approval-surface registry entry for the server's guarded driver. The
    /// person completes the step in the window; closing it ends the session.
    #[arg(long, requires = "url", requires = "request_id")]
    pub approval_surface: bool,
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
        // Surface KIND selection (Interactive-Login-Requests M5, normative
        // decision 5 — viewer-centric surface). When this login is driven by the
        // durable `LoginRequest` model (a `request_id` is present), the surface
        // transport must ALWAYS be the request-owned nested-Sway `DisplaySession`
        // + `wayvnc`/`noVNC` bind (i.e. `RemoteView`), regardless of THIS
        // process's environment: the requester may be a headless cloud executor
        // with no display, yet the surface must be reachable so whoever opens the
        // Inbox on their own device can drive it. Which handle the *viewer* is
        // handed — a `RemoteView` `/novnc/` path or a `LocalDesktop` window
        // handoff — is decided at surface-open time by the viewer's environment
        // (the `/login-requests/{id}/surface` endpoint), not here by the
        // requester's. The requester-side `LinuxLocalDesktopDetector` therefore
        // only governs the legacy standalone invocation (no request id), where the
        // launching TTY *is* the viewer.
        let surface = if self.request_id.is_some() {
            LoginSessionSurface::RemoteView
        } else {
            match crate::display_session::LinuxLocalDesktopDetector::detect().login_surface() {
                crate::display_session::LinuxLoginSurface::LocalDesktop => {
                    LoginSessionSurface::LocalDesktop
                }
                crate::display_session::LinuxLoginSurface::RemoteView => {
                    LoginSessionSurface::RemoteView
                }
            }
        };
        // `--url` takes precedence over `--service`: an arbitrary URL routes to
        // the RealChromium path with a manual completion signal, while a bare
        // `--service` keeps its exact existing engine selection.
        let target = match &self.url {
            Some(url) => LoginTarget::Url(url.clone()),
            None => LoginTarget::Service(self.service),
        };
        let browser = target.resolve_browser(self.browser);
        let replaced = match &target {
            LoginTarget::Service(service) => Some(service.display_name()),
            LoginTarget::Url(_) => None,
        };
        let metadata_dir = profile_dir.clone();
        run_login_session_with_context(
            profile_dir,
            target,
            browser,
            surface,
            &self.novnc,
            &self.vnc,
            LoginSurfaceContext {
                request_id: self.request_id.clone(),
                owner: self.owner.clone(),
                approval_surface: self.approval_surface,
            },
        )
        .await?;
        // The login replaced the provider's session: forget the email
        // recorded for the previous one (`specs/Chat-History-Sync-State.md`
        // §4.1.1 "Replacing a session clears its email"). Best effort.
        if let Some(provider) = replaced {
            if let Err(e) =
                crate::chat_history_cmd::clear_recorded_provider_emails(&metadata_dir, &[provider])
            {
                tracing::warn!(error = %format!("{e:#}"), "cannot clear the recorded account email");
            }
        }
        Ok(())
    }
}

/// Identity of the durable `LoginRequest` that owns this surface, plus the
/// owner permitted to drive it. The surface entry is keyed by `request_id` in
/// the request-id-keyed registry (Interactive-Login-Requests M2), replacing the
/// single global remote-view state file. When no request id is supplied (the
/// standalone `ah desktop login-session` path predating the durable model), a
/// stable per-invocation id is derived so the surface still gets its own
/// isolated registry entry rather than a global one.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Default)]
pub(crate) struct LoginSurfaceContext {
    /// The owning `LoginRequest` id, when this login is driven by the durable
    /// request model. `None` for the legacy standalone CLI invocation.
    pub request_id: Option<String>,
    /// The identity permitted to drive the surface (the request owner). `None`
    /// applies no owner check (single-user local dev).
    pub owner: Option<String>,
    /// The surface hosts an approval request's prepared page, not a login
    /// (`--approval-surface`).
    pub approval_surface: bool,
}

#[cfg(target_os = "linux")]
impl LoginSurfaceContext {
    /// The registry key for this surface: the durable request id when present,
    /// otherwise a stable per-invocation id derived from the process id.
    fn registry_key(&self) -> String {
        self.request_id.clone().unwrap_or_else(|| format!("cli-{}", std::process::id()))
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
) -> Result<()> {
    run_login_session_with_context(
        profile_dir,
        LoginTarget::Service(service),
        browser,
        surface,
        novnc,
        vnc,
        LoginSurfaceContext::default(),
    )
    .await
}

#[cfg(target_os = "linux")]
pub(crate) async fn run_login_session_with_context(
    profile_dir: std::path::PathBuf,
    target: LoginTarget,
    browser: LoginSessionBrowser,
    surface: LoginSessionSurface,
    novnc: &str,
    vnc: &str,
    surface_ctx: LoginSurfaceContext,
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
            println!("Login session ready for service: {}", target.display_name());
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
            run_visible_login(profile_dir, target, browser).await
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

            // Register the surface in the request-id-keyed registry when the
            // request enters `Pending` (Interactive-Login-Requests M2, normative
            // decision 4). Each request owns its own entry — its wayvnc/noVNC
            // endpoint, its detached host PIDs, its `/novnc/{id}/…` proxy scope —
            // replacing the single global remote-view state file, so concurrent
            // logins never collide. The engine is pinned to a real system
            // Chromium (never Electron) regardless of provider.
            let registry_key = surface_ctx.registry_key();
            let pids = provider.pids();
            let entry = ah_domain_types::login_surface::LoginSurfaceEntry {
                request_id: registry_key.clone(),
                owner: surface_ctx.owner.clone(),
                surface: ah_domain_types::login_surface::LoginSurface::remote_view(
                    &registry_key,
                    target.provider_label(),
                ),
                config: Some(config.clone()),
                status: Some(status.clone()),
                pids: pids.clone(),
            };
            if let Err(error) = super::login_surface_registry::register_surface(&entry) {
                let _ = provider.stop();
                let _ = super::login_surface_registry::teardown_surface(&registry_key);
                return Err(error).context("Failed to register login surface entry");
            }

            println!("Login session ready for service: {}", target.display_name());
            println!("  Profile:     {}", profile_name);
            println!("  VNC bind:    {}  (loopback only)", vnc);
            println!(
                "  noVNC:       {}  (loopback; reached via the WebUI same-origin /novnc/ proxy)",
                novnc
            );
            println!();
            println!(
                "Open the WebUI Inbox → the LOGIN REQUIRED task card to view and complete the login."
            );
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

            // An approval request's prepared page: the browser carries the
            // approval surface's window identity and reports its DevTools port.
            let approval =
                surface_ctx.approval_surface.then(|| surface_ctx.request_id.clone()).flatten();
            let outcome = run_visible_login_with_display(
                profile_dir,
                target,
                browser,
                display_session,
                approval,
            )
            .await;

            // Tear the surface down on the (terminal) end of the login — the
            // surface's lifetime is the request's lifetime, not a clock. This is
            // the request-scoped replacement for `clear_state()`.
            println!("Shutting down remote-view session...");
            let _ = provider.stop();
            let _ = super::login_surface_registry::teardown_surface(&registry_key);
            println!("Done.");

            outcome
        }
    }
}

#[cfg(target_os = "linux")]
async fn run_visible_login(
    profile_dir: std::path::PathBuf,
    target: LoginTarget,
    browser: LoginSessionBrowser,
) -> Result<()> {
    let display_session = crate::display_session::DisplaySession::ensure()
        .context("Failed to ensure a display session for the login browser")?;
    run_visible_login_with_display(profile_dir, target, browser, display_session, None).await
}

#[cfg(target_os = "linux")]
async fn run_visible_login_with_display(
    profile_dir: std::path::PathBuf,
    target: LoginTarget,
    browser: LoginSessionBrowser,
    display_session: crate::display_session::DisplaySession,
    approval_request: Option<String>,
) -> Result<()> {
    match browser {
        LoginSessionBrowser::EmbeddedAutomation => {
            // The Electron `awaitLogin` engine only exists for a built-in
            // service (it keys completion off the provider). A custom `--url`
            // never resolves to this engine (`LoginTarget::resolve_browser`
            // forces RealChromium), so this branch always has a service.
            let service = match target {
                LoginTarget::Service(service) => service,
                LoginTarget::Url(url) => bail!(
                    "the embedded automation browser cannot host a custom --url login ({url}); \
                     a custom URL requires the real Chromium engine"
                ),
            };
            run_embedded_login_with_display(profile_dir, service, display_session).await
        }
        LoginSessionBrowser::RealChromium => {
            run_real_chromium_login_with_display(
                profile_dir,
                target,
                display_session,
                approval_request,
            )
            .await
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
    // The login surface's lifetime is the request's lifetime, not a clock
    // (Interactive-Login-Requests M2, normative decision 3): there is no
    // `AH_LOGIN_TIMEOUT_SECS` bound. Pass an unbounded (zero-sentinel) timeout to
    // the await-login RPC so it waits for as long as the request stays Pending.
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
    target: LoginTarget,
    display_session: crate::display_session::DisplaySession,
    approval_request: Option<String>,
) -> Result<()> {
    let user_data_dir = ensure_managed_chromium_user_data_dir(&profile_dir)?;

    let browser_binary = crate::browser_profiles::commands::find_chromium_binary();
    if approval_request.is_some() {
        // Chromium writes the port it picked here; a stale file from an earlier
        // run would name a port nothing listens on.
        let _ = std::fs::remove_file(user_data_dir.join(DEVTOOLS_ACTIVE_PORT_FILE));
    }
    let mut child = real_chromium_command(
        &browser_binary,
        &user_data_dir,
        &target,
        &display_session,
        approval_request.as_deref(),
    )
    .spawn()
    .with_context(|| {
        format!(
            "Failed to launch real Chromium login browser (tried '{}'). Ensure a Chromium-family browser is installed.",
            browser_binary
        )
    })?;
    // The surface's DevTools port, for the server's guarded driver, for as long
    // as the browser runs (removed again when this function returns).
    let _approval_entry = match &approval_request {
        Some(request_id) => Some(register_approval_surface(request_id, &user_data_dir).await?),
        None => None,
    };

    // A custom `--url` has no automation provider to auto-detect login against,
    // so it uses a MANUAL completion signal instead of the provider-verification
    // poll below: the user closes the login window when finished (its session
    // persists in the profile's Chromium user-data-dir, identical to the service
    // flow), or Ctrl-C aborts. This is a definite exit — it never blocks forever.
    let service = match target {
        LoginTarget::Service(service) => service,
        LoginTarget::Url(url) => return run_manual_url_login_wait(&mut child, &url).await,
    };

    let provider = service_to_chat_service(service);
    // No clock governs the login window (Interactive-Login-Requests M2, normative
    // decision 3): it stays open for as long as the request is Pending, torn down
    // only by a terminal transition (Ctrl-C / detected completion / the request
    // registry teardown). There is no `AH_LOGIN_TIMEOUT_SECS` deadline.

    loop {
        let verify_display_session = display_session.detached_child_env();
        let verify_outcome = tokio::task::spawn_blocking({
            let profile_dir = profile_dir.clone();
            move || {
                crate::cloud_coding::verify_chat_service_login_with_display_session(
                    provider,
                    &profile_dir,
                    // The interactive login flow drives its own real browser;
                    // its post-login verification uses the Electron path.
                    None,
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

/// Wait for a manual completion of a custom-`--url` login. There is no provider
/// to auto-detect against, so completion is signalled by the user closing the
/// login window (the persisted user-data-dir keeps the session) — reported as
/// success — or by Ctrl-C, which kills the window and aborts. Either way this is
/// a definite exit; it never blocks forever.
#[cfg(target_os = "linux")]
async fn run_manual_url_login_wait(child: &mut tokio::process::Child, url: &Url) -> Result<()> {
    println!(
        "\nComplete the login for {url} in the real Chromium window shown over the remote viewer."
    );
    println!("When you are done, close the login window to finish — the session is saved to the");
    println!("profile for later headless `ah browser run-script`. Press Ctrl-C to abort instead.");

    // Poll for the window being closed (try_wait) and interleave a Ctrl-C
    // watch, mirroring the service-path loop below. Closing the window is the
    // "done" affordance for a custom URL — it exits with success, its session
    // persisted in the profile's Chromium user-data-dir. Ctrl-C kills the window
    // and aborts. Either way this returns; it never blocks forever.
    loop {
        if let Some(exit_status) = child.try_wait()? {
            println!(
                "\nLogin window closed; the session has been saved to the profile. (status={exit_status})"
            );
            return Ok(());
        }

        tokio::select! {
            _ = sleep(Duration::from_secs(1)) => {}
            _ = tokio::signal::ctrl_c() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                println!("\nAborted by user.");
                return Err(anyhow!("login session aborted by user"));
            }
        }
    }
}

/// The file Chromium writes in its user-data directory with the DevTools port
/// it picked (first line) when started with `--remote-debugging-port=0`.
#[cfg(target_os = "linux")]
const DEVTOOLS_ACTIVE_PORT_FILE: &str = "DevToolsActivePort";

/// How long the browser has to report its DevTools port.
#[cfg(target_os = "linux")]
const DEVTOOLS_PORT_TIMEOUT: Duration = Duration::from_secs(30);

/// The port in a `DevToolsActivePort` file's text: its first line, if a
/// non-zero port number.
#[cfg(target_os = "linux")]
fn parse_devtools_port(text: &str) -> Option<u16> {
    text.lines().next()?.trim().parse::<u16>().ok().filter(|port| *port != 0)
}

/// Wait for the browser to report its DevTools port in `user_data_dir`.
#[cfg(target_os = "linux")]
async fn wait_for_devtools_port(user_data_dir: &std::path::Path, timeout: Duration) -> Result<u16> {
    let file = user_data_dir.join(DEVTOOLS_ACTIVE_PORT_FILE);
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(port) =
            std::fs::read_to_string(&file).ok().as_deref().and_then(parse_devtools_port)
        {
            return Ok(port);
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("the approval surface's browser did not report its DevTools port in time");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Removes an approval request's registry entry when the surface ends.
#[cfg(target_os = "linux")]
struct ApprovalEntryGuard(String);

#[cfg(target_os = "linux")]
impl Drop for ApprovalEntryGuard {
    fn drop(&mut self) {
        if let Some(path) = ah_domain_types::login_surface::approval_entry_path(&self.0) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Record the DevTools port of the approval surface of `request_id`, for the
/// server's guarded driver (`ah_domain_types::login_surface::ApprovalSurfaceEntry`).
#[cfg(target_os = "linux")]
async fn register_approval_surface(
    request_id: &str,
    user_data_dir: &std::path::Path,
) -> Result<ApprovalEntryGuard> {
    let cdp_port = wait_for_devtools_port(user_data_dir, DEVTOOLS_PORT_TIMEOUT).await?;
    ah_domain_types::login_surface::store_approval_entry(
        &ah_domain_types::login_surface::ApprovalSurfaceEntry {
            request_id: request_id.to_string(),
            cdp_port,
        },
    )
    .context("cannot record the approval surface's DevTools port")?;
    Ok(ApprovalEntryGuard(request_id.to_string()))
}

#[cfg(target_os = "linux")]
fn real_chromium_command(
    browser_binary: &str,
    user_data_dir: &std::path::Path,
    target: &LoginTarget,
    display_session: &crate::display_session::DisplaySession,
    approval_request: Option<&str>,
) -> Command {
    let mut command = Command::new(browser_binary);
    command
        .arg(format!("--user-data-dir={}", user_data_dir.display()))
        .arg("--password-store=basic")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--new-window");
    if let Some(request_id) = approval_request {
        // The window's application identity (X11 WM_CLASS, Wayland app_id): the
        // screen-activity exclusions recognise it and never capture the page
        // (APR-AREQ3). The DevTools endpoint is loopback-only, on a port the
        // browser picks, and is for the server's guarded driver alone.
        command
            .arg(format!(
                "--class={}",
                ah_screen_activity::exclusions::approval_surface_app_id(request_id)
            ))
            .arg("--remote-debugging-address=127.0.0.1")
            .arg("--remote-debugging-port=0");
    }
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
    command.arg(target.login_url());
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn default_service_is_chatgpt() {
        assert_eq!(LoginService::default(), LoginService::Chatgpt);
    }

    // --- Generic-URL login (M0 Phase 4) --------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn url_arg_parses_a_bank_login_url() {
        let args = LoginSessionArgsCli::parse_from([
            "login-session",
            "--url",
            "https://online.unicreditbulbank.bg",
        ])
        .args;
        assert_eq!(
            args.url.as_ref().map(Url::as_str),
            Some("https://online.unicreditbulbank.bg/")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn service_arg_still_parses_without_url() {
        let args = LoginSessionArgsCli::parse_from(["login-session", "--service", "chatgpt"]).args;
        assert_eq!(args.service, LoginService::Chatgpt);
        assert!(args.url.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn url_is_optional_and_absent_by_default() {
        // `--service` remains optional (it has a default) and `--url` is simply
        // absent when not supplied — the service path is unchanged.
        let args = LoginSessionArgsCli::parse_from(["login-session"]).args;
        assert!(args.url.is_none());
        assert_eq!(args.service, LoginService::Chatgpt);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn url_is_accepted_without_service_and_takes_precedence() {
        // `--url` supplied with no `--service`: service falls back to its default
        // but the resolved target is the URL (precedence), so the service value is
        // irrelevant.
        let args = LoginSessionArgsCli::parse_from([
            "login-session",
            "--url",
            "https://online.unicreditbulbank.bg",
        ])
        .args;
        let target = match &args.url {
            Some(url) => LoginTarget::Url(url.clone()),
            None => LoginTarget::Service(args.service),
        };
        assert!(matches!(target, LoginTarget::Url(_)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bad_url_is_rejected_at_parse_time() {
        // A bare host has no scheme (a relative URL) and must be rejected.
        assert!(
            LoginSessionArgsCli::try_parse_from(["login-session", "--url", "not a url"]).is_err()
        );
        assert!(
            LoginSessionArgsCli::try_parse_from([
                "login-session",
                "--url",
                "online.unicreditbulbank.bg",
            ])
            .is_err()
        );
        // A non-HTTP(S) scheme is rejected too.
        assert!(
            LoginSessionArgsCli::try_parse_from(["login-session", "--url", "ftp://example.com"])
                .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_login_url_accepts_http_and_https_only() {
        assert!(parse_login_url("https://online.unicreditbulbank.bg").is_ok());
        assert!(parse_login_url("http://example.com/login").is_ok());
        assert!(parse_login_url("ftp://example.com").is_err());
        assert!(parse_login_url("not-a-url").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn url_target_resolves_to_real_chromium_regardless_of_browser_choice() {
        let url = Url::parse("https://online.unicreditbulbank.bg").unwrap();
        let target = LoginTarget::Url(url.clone());
        // Every `--browser` choice still yields RealChromium for a custom URL:
        // an arbitrary bank has no provider for the Electron awaitLogin path.
        for choice in [
            LoginBrowserChoice::Auto,
            LoginBrowserChoice::RealChromium,
            LoginBrowserChoice::Embedded,
        ] {
            assert_eq!(
                target.resolve_browser(choice),
                LoginSessionBrowser::RealChromium
            );
        }
        // The opened URL is exactly the supplied one, and there is no automation
        // provider (a stable placeholder is recorded on the surface instead).
        assert_eq!(target.login_url(), url.to_string());
        assert_eq!(target.provider_label(), "custom");
        assert_eq!(target.display_name(), "online.unicreditbulbank.bg");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn service_target_resolution_is_unchanged() {
        // A `Service` target resolves url/provider/engine exactly as the legacy
        // `--service` path did — this pins byte-for-byte parity.
        let target = LoginTarget::Service(LoginService::Chatgpt);
        assert_eq!(target.login_url(), "https://chatgpt.com");
        assert_eq!(target.provider_label(), "chatgpt");
        assert_eq!(target.display_name(), "chatgpt");
        // `Auto` mirrors the service's own class (ChatGPT → embedded, Gemini →
        // real Chromium), and an explicit override still applies.
        assert_eq!(
            LoginTarget::Service(LoginService::Chatgpt).resolve_browser(LoginBrowserChoice::Auto),
            LoginSessionBrowser::EmbeddedAutomation
        );
        assert_eq!(
            LoginTarget::Service(LoginService::Gemini).resolve_browser(LoginBrowserChoice::Auto),
            LoginSessionBrowser::RealChromium
        );
        assert_eq!(
            LoginTarget::Service(LoginService::Chatgpt)
                .resolve_browser(LoginBrowserChoice::RealChromium),
            LoginSessionBrowser::RealChromium
        );
        assert_eq!(
            LoginTarget::Service(LoginService::Gemini)
                .resolve_browser(LoginBrowserChoice::Embedded),
            LoginSessionBrowser::EmbeddedAutomation
        );
    }

    /// Interactive-Login-Requests M6 acceptance
    /// (`e2e_desktop_login_session_uses_login_request`): `ah desktop
    /// login-session` drives a `LoginRequest` end to end through the
    /// request-id-keyed surface registry — NOT the removed global
    /// `ah-remote-view-state.json` — with no `AH_LOGIN_TIMEOUT_SECS` governing
    /// the window and no global state file created.
    ///
    /// The nested-compositor + real-browser tail cannot run in a unit test, so
    /// this exercises the request-scoped invariants the command now guarantees:
    ///
    /// 1. The CLI accepts `--request-id`/`--owner`, binding the surface to a
    ///    durable `LoginRequest` and its owner.
    /// 2. A request id produces a request-scoped registry key (the request id
    ///    itself), never the single-global path.
    /// 3. Registering the surface for that request writes ONLY a request-scoped
    ///    registry entry (`login-surface-<id>.json`) under the registry dir —
    ///    there is no single-global state file — even with a tiny
    ///    `AH_LOGIN_TIMEOUT_SECS` set (the lifetime is the request's, not a
    ///    clock).
    /// 4. The terminal teardown removes the request's entry.
    ///
    /// The complementary structural guarantee — that no code path reads or
    /// writes the removed global `ah-remote-view-state.json` at all — is pinned
    /// by `verify_no_global_remote_view_state_remains` in
    /// `tests/login_request_m6.rs`.
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn e2e_desktop_login_session_uses_login_request() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_domain_types::login_surface::{self, LoginSurface, LoginSurfaceEntry};

        // A per-test surface registry dir so the request-scoped entry is
        // isolated from other test processes.
        let registry_dir = tempfile::tempdir().expect("registry dir");

        struct EnvGuard(&'static str, Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                unsafe {
                    match &self.1 {
                        Some(v) => std::env::set_var(self.0, v),
                        None => std::env::remove_var(self.0),
                    }
                }
            }
        }
        let _reg_guard = EnvGuard(
            "AH_LOGIN_SURFACE_REGISTRY_DIR",
            std::env::var_os("AH_LOGIN_SURFACE_REGISTRY_DIR"),
        );
        // A tiny former timeout must have no effect: the surface lifetime is the
        // request lifetime, not a clock.
        let _timeout_guard = EnvGuard(
            "AH_LOGIN_TIMEOUT_SECS",
            std::env::var_os("AH_LOGIN_TIMEOUT_SECS"),
        );
        unsafe {
            std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", registry_dir.path());
            std::env::set_var("AH_LOGIN_TIMEOUT_SECS", "1");
        }

        // (1) The CLI binds the surface to a durable LoginRequest + owner.
        let request_id = "login-req-m6-e2e";
        let owner = "123e4567-e89b-12d3-a456-426614174000";
        let args = LoginSessionArgsCli::parse_from([
            "login-session",
            "--service",
            "gemini",
            "--request-id",
            request_id,
            "--owner",
            owner,
        ])
        .args;
        assert_eq!(args.request_id.as_deref(), Some(request_id));
        assert_eq!(args.owner.as_deref(), Some(owner));

        // (2) A request id keys the surface by the request id itself (never a
        //     global/single-session path).
        #[cfg(target_os = "linux")]
        {
            let ctx = LoginSurfaceContext {
                request_id: Some(request_id.to_string()),
                owner: Some(owner.to_string()),
                approval_surface: false,
            };
            assert_eq!(ctx.registry_key(), request_id);
            // A standalone (task-less) invocation still gets its OWN isolated,
            // request-scoped key — not the removed global session.
            let standalone = LoginSurfaceContext::default();
            assert!(standalone.registry_key().starts_with("cli-"));
            assert_ne!(standalone.registry_key(), request_id);
        }

        // (3) Registering the request's surface writes a request-scoped entry
        //     and NO global state file, regardless of AH_LOGIN_TIMEOUT_SECS.
        let entry = LoginSurfaceEntry {
            request_id: request_id.to_string(),
            owner: Some(owner.to_string()),
            surface: LoginSurface::remote_view(request_id, "gemini"),
            config: None,
            status: None,
            pids: vec![],
        };
        super::super::login_surface_registry::register_surface(&entry)
            .expect("register request-scoped surface");

        let loaded = login_surface::load_entry(request_id).expect("request-scoped entry present");
        assert_eq!(loaded.request_id, request_id);
        assert_eq!(loaded.owner.as_deref(), Some(owner));
        // The registry dir holds the request-id-keyed entry — a request-scoped
        // file, not a single-global one.
        let expected_entry = registry_dir.path().join(format!("login-surface-{request_id}.json"));
        assert!(
            expected_entry.exists(),
            "surface must be persisted request-scoped at {}",
            expected_entry.display()
        );
        // Exactly one surface entry exists for this request; nothing global.
        let entry_count = std::fs::read_dir(registry_dir.path())
            .expect("read registry dir")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("login-surface-"))
            .count();
        assert_eq!(entry_count, 1, "exactly one request-scoped surface entry");

        // (4) Terminal teardown removes the request's entry.
        super::super::login_surface_registry::teardown_surface(request_id)
            .expect("teardown request-scoped surface");
        assert!(
            login_surface::load_entry(request_id).is_none(),
            "surface must be torn down on the request's terminal transition"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn oauth_gated_services_use_real_chromium_login() {
        assert_eq!(
            LoginService::Gemini.login_browser(),
            LoginSessionBrowser::RealChromium
        );
        assert_eq!(
            LoginService::Claude.login_browser(),
            LoginSessionBrowser::EmbeddedAutomation
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn login_session_defaults_keep_remote_view_on_loopback() {
        let args = LoginSessionArgsCli::parse_from(["login-session"]).args;
        assert_eq!(args.novnc, "127.0.0.1:6080");
        assert_eq!(args.vnc, "127.0.0.1:5900");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn login_session_rejects_non_loopback_vnc_bindings() {
        let err = assert_loopback_endpoint("0.0.0.0:5900", "VNC").expect_err("must reject");
        assert!(err.to_string().contains("loopback"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn login_session_rejects_invalid_ports() {
        let err = assert_loopback_endpoint("127.0.0.1:not-a-port", "VNC")
            .expect_err("must reject invalid ports");
        assert!(err.to_string().contains("valid non-zero TCP port"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn login_session_accepts_all_supported_loopback_hosts() {
        for endpoint in ["127.0.0.1:5900", "::1:5900", "[::1]:5900"] {
            assert_loopback_endpoint(endpoint, "VNC")
                .unwrap_or_else(|error| panic!("{endpoint} should be accepted: {error}"));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn login_session_rejects_hostname_based_loopback_aliases() {
        let err = assert_loopback_endpoint("localhost:5900", "VNC")
            .expect_err("must reject hostname-based loopback aliases");
        assert!(err.to_string().contains("loopback"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn real_chromium_command_uses_profile_display_and_service_url() {
        let display_session =
            crate::display_session::DisplaySession::for_test_wayland("wayland-test-7");
        let user_data_dir =
            std::path::Path::new("/tmp/agent-browser-profiles/default/browsers/chromium");
        let command = real_chromium_command(
            "/usr/bin/chromium",
            user_data_dir,
            &LoginTarget::Service(LoginService::Gemini),
            &display_session,
            None,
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
    #[serial_test::parallel(env)]
    fn real_chromium_command_opens_custom_url_for_url_target() {
        let display_session =
            crate::display_session::DisplaySession::for_test_wayland("wayland-test-8");
        let user_data_dir =
            std::path::Path::new("/tmp/agent-browser-profiles/default/browsers/chromium");
        let url = Url::parse("https://online.unicreditbulbank.bg/login").unwrap();
        let command = real_chromium_command(
            "/usr/bin/chromium",
            user_data_dir,
            &LoginTarget::Url(url.clone()),
            &display_session,
            None,
        );

        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        // The custom URL is the last argument passed to Chromium — the browser
        // navigates straight to the bank's login page.
        assert_eq!(args.last().map(String::as_str), Some(url.as_str()));
        assert!(args.contains(&format!("--user-data-dir={}", user_data_dir.display())));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn display_session_wayland_display_prefers_session_override() {
        let display_session =
            crate::display_session::DisplaySession::for_test_wayland("wayland-test-9");

        let wayland_display =
            display_session_wayland_display(&display_session).expect("wayland display");

        assert_eq!(wayland_display, "wayland-test-9");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn take_spawned_login_host_pid_consumes_available_pid() {
        let (pid_tx, pid_rx) = mpsc::sync_channel(1);
        pid_tx.send(4242).expect("pid should be sent");

        assert_eq!(take_spawned_login_host_pid(&pid_rx), Some(4242));
        assert_eq!(take_spawned_login_host_pid(&pid_rx), None);
    }
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn approval_surface_window_carries_the_identity_the_capture_exclusions_recognise() {
        // APR-AREQ3: the approval surface is never recorded. The window's
        // application identity is what screen capture recognises it by, so the
        // command that launches the browser must set exactly that identity,
        // and its DevTools endpoint must be loopback on a browser-chosen port.
        let display_session =
            crate::display_session::DisplaySession::for_test_wayland("wayland-test-10");
        let url = Url::parse("https://shop.example.test/checkout").unwrap();
        let command = real_chromium_command(
            "/usr/bin/chromium",
            std::path::Path::new("/tmp/agent-browser-profiles/default/browsers/chromium"),
            &LoginTarget::Url(url.clone()),
            &display_session,
            Some("4711"),
        );
        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let identity = ah_screen_activity::exclusions::approval_surface_app_id("4711");
        assert!(args.contains(&format!("--class={identity}")), "{args:?}");
        assert!(
            args.contains(&"--remote-debugging-address=127.0.0.1".to_string()),
            "{args:?}"
        );
        assert!(
            args.contains(&"--remote-debugging-port=0".to_string()),
            "{args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some(url.as_str()));
        assert!(
            ah_screen_activity::exclusions::ExclusionPolicy::always_on()
                .is_approval_surface(&[identity.as_str()])
        );

        // A login window is not an approval surface: no identity, no endpoint.
        let login = real_chromium_command(
            "/usr/bin/chromium",
            std::path::Path::new("/tmp/agent-browser-profiles/default/browsers/chromium"),
            &LoginTarget::Url(url),
            &display_session,
            None,
        );
        let login_args = login
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            !login_args
                .iter()
                .any(|a| a.starts_with("--class=") || a.starts_with("--remote-debugging")),
            "{login_args:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn devtools_port_is_the_first_nonzero_line() {
        assert_eq!(
            parse_devtools_port("40123\n/devtools/browser/abc\n"),
            Some(40123)
        );
        for bad in ["", "0\n", "abc\n", "70000\n", "\n40123"] {
            assert_eq!(parse_devtools_port(bad), None, "{bad:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_browsers_devtools_port_is_awaited_and_a_missing_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(DEVTOOLS_ACTIVE_PORT_FILE);
        let writer = {
            let file = file.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                std::fs::write(file, "40123\n/devtools/browser/abc\n").unwrap();
            })
        };
        assert_eq!(
            wait_for_devtools_port(dir.path(), Duration::from_secs(5)).await.unwrap(),
            40123
        );
        writer.await.unwrap();
        let empty = tempfile::tempdir().unwrap();
        assert!(wait_for_devtools_port(empty.path(), Duration::from_millis(300)).await.is_err());
    }
}
