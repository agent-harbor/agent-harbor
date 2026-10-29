// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ElectronSetupBrowser`: the production visible-window browser of the
//! Tier-1 forwarding playbooks (`specs/Email-Login-Link-Forwarding.md` § 4,
//! "Visible-window browser backend"; Credential-Automation M23, CM5 part A2).
//!
//! It drives ONE headed real Chromium-family window on the operator's
//! display through the Electron automation host
//! (`electron-app/src/main/setup-browser.ts`), which launches it with
//! Playwright's `launchPersistentContext` over a debugging pipe — the same
//! real-Chromium engine as `ah ask --browser`. What it guarantees:
//!
//! * **Visible, proven.** The window mode is always
//!   [`WindowMode::VisibleManaged`]; nothing here can ask for a hidden or
//!   headless window (the host's open request has no such field, and the
//!   host rejects one). The window is opened, and must return
//!   [`VisibilityEvidence`] that passes (not minimized, at least 400 × 300,
//!   `visibilityState` `visible` without the Page Visibility override; the
//!   host restores it once), before the CLI creates the login mailbox. For a
//!   production target the operator's own display is required: Agent
//!   Harbor's nested compositor is never started for it
//!   ([`DisplaySession::require_operator_display_from`]).
//! * **Profile.** By default a throw-away user-data directory (mode `0700`,
//!   under `$XDG_RUNTIME_DIR/agent-harbor/forwarding-setup/` on Linux) that is
//!   deleted when the window closes; the operator signs in as the run's first
//!   step-up. With `--browser-profile <NAME>`, the managed `browsers/chromium`
//!   directory of an existing Agent Browser Profile, whose `.ah-browser.lock`
//!   is held for the run. Cookies are never imported or exported.
//! * **No storage, no secrets in logs.** The host answers no cookie, storage,
//!   screenshot, HTML or script request; setup calls are traced by method and
//!   id only, because `fill` and `select` carry the inbound address.
//! * **One window for the run.** It stays open across step-up pauses and is
//!   brought to the front before each prompt; the operator closing it ends the
//!   run ([`BrowserError::WindowClosed`]).
//! * **On a screen, and headed (part B).** The evidence carries the window's
//!   bounds, every display's work area and the browser's own `product` and
//!   user agent; `VisibilityEvidence::is_visible` recomputes the on-screen
//!   rule and the `HeadlessChrome` check from them, so a window placed off
//!   every screen (after the host's one repair) or a browser a wrapper made
//!   headless is refused (`window-not-visible`). The host also refuses to
//!   launch when the environment the browser would inherit asks for
//!   `--headless`; that refusal arrives here as `window-not-visible` too.
//!
//! The RPC transport sits behind [`SetupBrowserTransport`] so the refusal and
//! wire-format rules can be tested without a browser.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_credentials::forwarding_setup::{
    BrowserError, ElementInfo, ElementRef, FoundText, Locator, MailProvider, Outline, PageSnapshot,
    PlaybookError, PlaybookTarget, RefAction, SetupBrowser, VisibilityEvidence, WindowBounds,
    WindowMode, WindowPlacement,
};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::browser_profile_lock::{
    PROFILE_LOCK_FILE, ProfileLockError, ReservedProfileLock, try_acquire_profile_lock,
};
use crate::cloud_coding::{ElectronRpcClient, SetupRpcReply, automation_rpc_error};
use crate::display_session::DisplaySession;

/// How long a single action may take in the window.
const ACTION_TIMEOUT: Duration = Duration::from_secs(30);
/// Extra time the CLI gives the host beyond an action's own timeout.
const RPC_GRACE: Duration = Duration::from_secs(30);
/// How long opening the window may take.
const OPEN_TIMEOUT: Duration = Duration::from_secs(90);

/// Which user-data directory the window uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupProfile {
    /// A new throw-away directory, deleted when the window closes.
    Throwaway,
    /// The managed Chromium directory of this existing Agent Browser Profile.
    Managed(String),
}

/// Which display the window opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupDisplay {
    /// The operator's display; never Agent Harbor's nested compositor.
    Operator,
    /// Any display, including the nested compositor (hermetic targets only).
    Hermetic,
}

/// What [`ElectronSetupBrowser::open`] opens.
#[derive(Debug, Clone)]
pub struct SetupBrowserOptions {
    /// The mail provider (its settings and dialog origins).
    pub provider: MailProvider,
    /// Where the provider lives; the window opens its Forwarding settings.
    pub target: PlaybookTarget,
    /// The first URL (on one of the provider's settings origins).
    pub start_url: String,
    /// The user-data directory.
    pub profile: SetupProfile,
    /// The display.
    pub display: SetupDisplay,
}

/// What [`ElectronSetupBrowser::open_for_origins`] opens (Tier 2).
#[derive(Debug, Clone)]
pub struct AgentSetupBrowserOptions {
    /// The operator-confirmed origins the window may load and act on.
    pub settings_origins: Vec<String>,
    /// Production, or a hermetic mock (the display rule).
    pub target: PlaybookTarget,
    /// The first URL (on one of the origins).
    pub start_url: String,
    /// The user-data directory.
    pub profile: SetupProfile,
    /// The display.
    pub display: SetupDisplay,
}

/// The window either open opens.
struct SetupWindow {
    settings_origins: Vec<String>,
    dialog_origins: Vec<String>,
    target: PlaybookTarget,
    start_url: String,
    profile: SetupProfile,
    display: SetupDisplay,
}

/// What closing the window reports.
#[derive(Debug, Default)]
pub struct CloseOutcome {
    /// A throw-away directory that could not be deleted (path and reason).
    pub cleanup_warning: Option<String>,
}

/// The RPC transport to the automation host (module documentation).
pub(crate) trait SetupBrowserTransport: Send {
    /// One setup call.
    fn call(&mut self, method: &str, params: Value, timeout: Duration) -> Result<SetupRpcReply>;
    /// Stop the host (closing every setup window it still has).
    fn shutdown(&mut self);
}

/// The real transport: an [`ElectronRpcClient`].
struct ElectronTransport {
    client: Option<ElectronRpcClient>,
}

impl SetupBrowserTransport for ElectronTransport {
    fn call(&mut self, method: &str, params: Value, timeout: Duration) -> Result<SetupRpcReply> {
        let client = self.client.as_mut().ok_or_else(|| anyhow!("the automation host is gone"))?;
        match method {
            "setupBrowserOpen" => client.call_setup_browser_open(params, timeout),
            "setupBrowserAct" => client.call_setup_browser_act(params, timeout),
            "setupBrowserClose" => {
                let session = params.get("sessionId").and_then(Value::as_str).unwrap_or_default();
                client.call_setup_browser_close(session, timeout)
            }
            other => bail!("{other} is not a setup call"),
        }
    }

    fn shutdown(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = client.shutdown();
        }
    }
}

/// The window's user-data directory and what must be undone when it closes.
#[derive(Debug)]
pub(crate) enum ProfileHandle {
    /// `root/browser` is the browser's directory, `root/host` the automation
    /// host's; `root` is deleted at the end.
    Throwaway { root: PathBuf },
    /// An existing profile, locked for the run; the host's own directory is a
    /// separate temporary directory.
    Managed {
        user_data_dir: PathBuf,
        host_dir: tempfile::TempDir,
        _lock: ReservedProfileLock,
    },
}

impl ProfileHandle {
    fn browser_dir(&self) -> PathBuf {
        match self {
            Self::Throwaway { root } => root.join("browser"),
            Self::Managed { user_data_dir, .. } => user_data_dir.clone(),
        }
    }

    fn host_dir(&self) -> PathBuf {
        match self {
            Self::Throwaway { root } => root.join("host"),
            Self::Managed { host_dir, .. } => host_dir.path().to_path_buf(),
        }
    }

    /// Delete a throw-away directory, retrying while the browser's last
    /// processes let go of it.
    fn remove(&self) -> Option<String> {
        let Self::Throwaway { root } = self else {
            return None;
        };
        let mut last_error = None;
        for _ in 0..20 {
            match std::fs::remove_dir_all(root) {
                Ok(()) => return None,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
                Err(error) => last_error = Some(error),
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        last_error.map(|error| {
            format!(
                "the throw-away browser profile {} could not be deleted: {error}",
                root.display()
            )
        })
    }
}

impl Drop for ProfileHandle {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

/// Create a private directory (`0700` on Unix).
fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).with_context(|| format!("create {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restrict {}", path.display()))?;
    }
    Ok(())
}

/// A new throw-away profile root (module documentation).
fn throwaway_root() -> Result<PathBuf> {
    let name = uuid::Uuid::new_v4().simple().to_string();
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| cfg!(target_os = "linux") && dir.is_dir())
        .map(|dir| dir.join("agent-harbor").join("forwarding-setup"))
        .unwrap_or_else(|| std::env::temp_dir().join("ah-forwarding-setup"));
    create_private_dir(&base)?;
    let root = base.join(name);
    create_private_dir(&root)?;
    create_private_dir(&root.join("browser"))?;
    create_private_dir(&root.join("host"))?;
    Ok(root)
}

/// Resolve the window's profile (module documentation). Nothing is created
/// for a managed profile except its `browsers/chromium` directory when the
/// profile exists without one.
fn resolve_profile(profile: &SetupProfile) -> Result<ProfileHandle> {
    match profile {
        SetupProfile::Throwaway => Ok(ProfileHandle::Throwaway {
            root: throwaway_root()?,
        }),
        SetupProfile::Managed(name) => {
            let dir = agent_browser_profiles::resolve_profile_dir(Some(name))
                .with_context(|| format!("resolve the browser profile '{name}'"))?;
            agent_browser_profiles::load_profile(&dir).map_err(|_| {
                anyhow!(
                    "browser profile '{name}' does not exist; create it with `ah browser-profiles \
                     create {name}`, or omit --browser-profile to use a throw-away profile"
                )
            })?;
            let lock = try_acquire_profile_lock(
                &dir.join(PROFILE_LOCK_FILE),
                &format!("forwarding-setup-{}", uuid::Uuid::new_v4().simple()),
                name,
            )
            .map_err(|error| match error {
                ProfileLockError::Held(holder) => anyhow!(
                    "browser profile '{name}' is in use ({}); close it (`ah browser kill {}`) \
                     and run setup again",
                    holder.instance_id,
                    holder.instance_id
                ),
                ProfileLockError::Io(error) => error,
            })?;
            let chromium = dir.join("browsers").join("chromium");
            if !chromium.is_dir() {
                create_private_dir(&chromium)?;
            }
            let user_data_dir = crate::browser_engine::managed_chromium_user_data_dir(&dir)?;
            let host_dir = tempfile::Builder::new()
                .prefix("ah-forwarding-setup-host-")
                .tempdir()
                .context("create the automation host's directory")?;
            Ok(ProfileHandle::Managed {
                user_data_dir,
                host_dir,
                _lock: lock,
            })
        }
    }
}

/// The Chromium-family browser `ah browser-profiles login` would use.
fn browser_executable() -> Result<PathBuf> {
    let candidate = crate::browser_profiles::commands::find_chromium_binary();
    which::which(&candidate).map_err(|_| {
        anyhow!(
            "no Chromium-family browser was found (Google Chrome, Chromium or Brave); install one \
             to set up forwarding in a browser window, or use --via api"
        )
    })
}

/// The display for `display` under `target`, from `env` (module
/// documentation). A production target always needs the operator's display.
pub(crate) fn setup_display(
    target: &PlaybookTarget,
    display: SetupDisplay,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<DisplaySession>, PlaybookError> {
    match (display, target.is_hermetic()) {
        (SetupDisplay::Hermetic, true) => DisplaySession::for_hermetic_setup()
            .map(Some)
            .map_err(|e| PlaybookError::NoVisibleDisplay(format!("{e:#}"))),
        (SetupDisplay::Hermetic, false) => Err(PlaybookError::NoVisibleDisplay(
            "a production setup window opens on the operator's display only".to_string(),
        )),
        (SetupDisplay::Operator, _) => DisplaySession::require_operator_display_from(env)
            .map(Some)
            .map_err(PlaybookError::NoVisibleDisplay),
    }
}

/// The `WAYLAND_DISPLAY` that `display` gives the automation host, if any.
fn display_wayland_socket(display: &DisplaySession) -> Option<String> {
    display
        .env_overrides()
        .into_iter()
        .find(|(key, _)| *key == "WAYLAND_DISPLAY")
        .and_then(|(_, value)| value)
}

/// Whether the automation host can have launched the browser under a Wayland
/// compositor, where a client cannot position its window (spec § 4,
/// "Visible-window hardening", "Wayland"): only on Linux, and only when the
/// host's environment names a Wayland socket, either the display session's
/// (`session_socket`) or the one this process inherited. Everywhere else the
/// window has global coordinates and the on-screen rule applies.
pub(crate) fn compositor_placement_possible(
    session_socket: Option<&str>,
    inherited: Option<&str>,
) -> bool {
    cfg!(target_os = "linux")
        && session_socket.or(inherited).is_some_and(|socket| !socket.trim().is_empty())
}

/// The `setupBrowserOpen` request of a Tier-1 provider (the unit test's view
/// of [`open_request_for`]).
#[cfg(test)]
pub(crate) fn open_request(
    provider: MailProvider,
    target: &PlaybookTarget,
    start_url: &str,
    executable: &Path,
    user_data_dir: &Path,
) -> Value {
    open_request_for(
        &target.settings_origins(provider),
        &target.dialog_origins(provider),
        start_url,
        executable,
        user_data_dir,
    )
}

/// The `setupBrowserOpen` request for `settings_origins` (a provider's, or
/// for Tier 2 the operator-confirmed web-mail origins). It has no headless,
/// offscreen or browser-argument field: the host's window is always headed.
pub(crate) fn open_request_for(
    settings_origins: &[String],
    dialog_origins: &[String],
    start_url: &str,
    executable: &Path,
    user_data_dir: &Path,
) -> Value {
    json!({
        "executablePath": executable.to_string_lossy(),
        "userDataDir": user_data_dir.to_string_lossy(),
        "settingsOrigins": settings_origins,
        "dialogOrigins": dialog_origins,
        "startUrl": start_url,
        "timeoutMs": OPEN_TIMEOUT.as_millis() as u64,
    })
}

/// The `BrowserError` a failed call means. Host messages are fixed text (no
/// parameter values); `locator` names what was addressed.
fn browser_error(error: &anyhow::Error, locator: Option<&Locator>) -> BrowserError {
    let what = locator.map(ToString::to_string).unwrap_or_else(|| "the page".to_string());
    let Some(rpc) = automation_rpc_error(error) else {
        return BrowserError::Navigation(format!("the automation host failed: {error:#}"));
    };
    let kind = rpc
        .data
        .as_ref()
        .and_then(|d| d.get("browserError"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "not-found" => BrowserError::NotFound(what),
        "ambiguous" => BrowserError::Ambiguous(what),
        "wrong-element" => BrowserError::WrongElement(what),
        "refused" => BrowserError::Refused(what, rpc.message.clone()),
        "too-many" => BrowserError::TooMany(what),
        "stale-reference" => BrowserError::StaleReference(what),
        "window-closed" | "session-not-found" => BrowserError::WindowClosed,
        _ => BrowserError::Navigation(rpc.message.clone()),
    }
}

struct Inner {
    transport: Box<dyn SetupBrowserTransport>,
    /// Kept alive for the window's lifetime (and dropped after it closes).
    display: Option<DisplaySession>,
}

/// The production setup browser (module documentation).
pub struct ElectronSetupBrowser {
    inner: Arc<Mutex<Inner>>,
    session_id: String,
    evidence: VisibilityEvidence,
    closed: Arc<AtomicBool>,
    profile: Mutex<Option<ProfileHandle>>,
}

impl std::fmt::Debug for ElectronSetupBrowser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElectronSetupBrowser")
            .field("session_id", &self.session_id)
            .field("evidence", &self.evidence)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

impl ElectronSetupBrowser {
    /// Run the browser preflight (display, browser, profile, automation host),
    /// open the window on `options.start_url`, and prove it is visible. Every
    /// failure happens here, before the caller creates anything.
    pub async fn open(options: SetupBrowserOptions) -> Result<Self> {
        let window = SetupWindow {
            settings_origins: options.target.settings_origins(options.provider),
            dialog_origins: options.target.dialog_origins(options.provider),
            target: options.target,
            start_url: options.start_url,
            profile: options.profile,
            display: options.display,
        };
        tokio::task::spawn_blocking(move || Self::open_blocking(window))
            .await
            .context("the setup window task failed")?
    }

    /// Tier 2: open the window on operator-confirmed `settings_origins` (a
    /// web-mail with no playbook), with the same preflight and visibility
    /// proof as [`Self::open`]. The first origin's page is `start_url`.
    pub async fn open_for_origins(options: AgentSetupBrowserOptions) -> Result<Self> {
        let window = SetupWindow {
            settings_origins: options.settings_origins,
            dialog_origins: Vec::new(),
            target: options.target,
            start_url: options.start_url,
            profile: options.profile,
            display: options.display,
        };
        tokio::task::spawn_blocking(move || Self::open_blocking(window))
            .await
            .context("the setup window task failed")?
    }

    fn open_blocking(options: SetupWindow) -> Result<Self> {
        let display = setup_display(&options.target, options.display, &|name| {
            std::env::var(name).ok()
        })?;
        let executable = browser_executable()?;
        let electron = ah_core::nodejs_interpreter::find_electron_for_automation().map_err(|e| {
            anyhow!(
                "the Agent Harbor automation host (Electron) was not found: {e}; install the Agent \
                 Harbor GUI, or use --via api"
            )
        })?;
        let profile = resolve_profile(&options.profile)?;
        let host_arg = format!("--user-data-dir={}", profile.host_dir().display());
        let session = display.as_ref().ok_or_else(|| anyhow!("no display"))?;
        let mut client = ElectronRpcClient::spawn_with_host_args(&electron, &[host_arg], session)?;
        let ready = Duration::from_secs(
            std::env::var("AH_ELECTRON_READY_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(120),
        );
        client.wait_for_ready(ready)?;
        let request = open_request_for(
            &options.settings_origins,
            &options.dialog_origins,
            &options.start_url,
            &executable,
            &profile.browser_dir(),
        );
        Self::open_with(
            Box::new(ElectronTransport {
                client: Some(client),
            }),
            request,
            &options.target,
            display,
            Some(profile),
        )
    }

    /// Open the window through `transport` (module documentation; the unit
    /// test's entry point).
    pub(crate) fn open_with(
        mut transport: Box<dyn SetupBrowserTransport>,
        request: Value,
        target: &PlaybookTarget,
        display: Option<DisplaySession>,
        profile: Option<ProfileHandle>,
    ) -> Result<Self> {
        let reply = match transport.call("setupBrowserOpen", request, OPEN_TIMEOUT + RPC_GRACE) {
            Ok(reply) => reply,
            Err(error) => {
                transport.shutdown();
                // The host refused a launch that would not be headed (part
                // B, "Headed check"): the operator's error, with its code.
                if let Some(rpc) = automation_rpc_error(&error) {
                    let kind = rpc.data.as_ref().and_then(|d| d.get("browserError"));
                    if kind.and_then(Value::as_str) == Some("window-not-visible") {
                        return Err(PlaybookError::WindowNotVisible(rpc.message.clone()).into());
                    }
                }
                return Err(error.context("open the setup window"));
            }
        };
        let session_id = reply.result.get("sessionId").and_then(Value::as_str).map(str::to_string);
        let evidence = reply
            .result
            .get("evidence")
            .cloned()
            .map(serde_json::from_value::<VisibilityEvidence>);
        let (session_id, evidence) = match (session_id, evidence) {
            (Some(id), Some(Ok(evidence))) => (id, evidence),
            _ => {
                transport.shutdown();
                bail!("the automation host answered setupBrowserOpen without a session");
            }
        };
        let browser = Self {
            inner: Arc::new(Mutex::new(Inner { transport, display })),
            session_id,
            evidence,
            closed: Arc::new(AtomicBool::new(false)),
            profile: Mutex::new(profile),
        };
        // A headless browser is never this backend's window, whatever the
        // target: the backend claims a visible window, and a wrapper that
        // made the browser headless broke that claim (part B, "Headed
        // check"). It is closed and refused before anything is created.
        if !browser.evidence.runs_headed() {
            browser.close_blocking();
            return Err(PlaybookError::WindowNotVisible(
                browser.evidence.failure().unwrap_or_else(|| "the browser runs headless".into()),
            )
            .into());
        }
        // `compositor` placement switches the on-screen rule off, so it is
        // not taken on the host's word: it holds only where the host runs
        // under Wayland, which this process decided (part B, "Wayland").
        if browser.evidence.placement == WindowPlacement::Compositor {
            let session_socket = browser
                .inner
                .lock()
                .ok()
                .and_then(|inner| inner.display.as_ref().and_then(display_wayland_socket));
            let inherited = std::env::var("WAYLAND_DISPLAY").ok();
            if !compositor_placement_possible(session_socket.as_deref(), inherited.as_deref()) {
                browser.close_blocking();
                return Err(PlaybookError::WindowNotVisible(
                    "the automation host reports a compositor-placed window, but the browser \
                     does not run under Wayland, so the window's position must be checked"
                        .to_string(),
                )
                .into());
            }
        }
        // A production window that cannot prove it is visible is closed and
        // refused before anything is created.
        if let Err(error) = ah_credentials::forwarding_setup::enforce_window_policy(
            WindowMode::VisibleManaged,
            Some(&browser.evidence),
            target,
        ) {
            browser.close_blocking();
            return Err(error.into());
        }
        Ok(browser)
    }

    /// What the window proved when it opened.
    pub fn evidence(&self) -> &VisibilityEvidence {
        &self.evidence
    }

    /// Test seam (spec § 4, "Visible-window hardening", "Test seam"): move
    /// the window to `bounds`. The host accepts it only for a session whose
    /// settings origins are all loopback (a hermetic target) and refuses it
    /// for a production session; it moves the window and reads nothing.
    pub async fn place_window(&self, bounds: WindowBounds) -> Result<(), BrowserError> {
        let fields = json!({
            "bounds": {
                "left": bounds.left,
                "top": bounds.top,
                "width": bounds.width,
                "height": bounds.height,
            }
        });
        self.act("placeWindow", fields, ACTION_TIMEOUT, None).await.map(|_| ())
    }

    /// Whether the operator closed the window (or the browser exited).
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// The browser's user-data directory (`None` once closed).
    pub fn user_data_dir(&self) -> Option<PathBuf> {
        self.profile
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(ProfileHandle::browser_dir)
    }

    /// Wait until the operator closes the window, polling once a second, for
    /// at most `limit`. `true` when it closed.
    pub async fn wait_closed(&self, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            if self.is_closed() || matches!(self.snapshot().await, Err(BrowserError::WindowClosed))
            {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Close the window, stop the host, delete a throw-away profile and
    /// release a managed profile's lock.
    pub async fn close(self) -> CloseOutcome {
        tokio::task::spawn_blocking(move || self.close_blocking())
            .await
            .unwrap_or_default()
    }

    fn close_blocking(&self) -> CloseOutcome {
        {
            let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !self.closed.swap(true, Ordering::SeqCst) {
                let _ = inner.transport.call(
                    "setupBrowserClose",
                    json!({ "sessionId": self.session_id }),
                    ACTION_TIMEOUT,
                );
            }
            inner.transport.shutdown();
            inner.display = None;
        }
        let profile = self.profile.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        CloseOutcome {
            cleanup_warning: profile.and_then(|p| p.remove()),
        }
    }

    /// One `setupBrowserAct` call.
    async fn act(
        &self,
        action: &str,
        mut fields: Value,
        timeout: Duration,
        locator: Option<&Locator>,
    ) -> Result<Value, BrowserError> {
        if self.is_closed() {
            return Err(BrowserError::WindowClosed);
        }
        fields["sessionId"] = json!(self.session_id);
        fields["action"] = json!(action);
        fields["timeoutMs"] = json!(timeout.as_millis() as u64);
        let inner = Arc::clone(&self.inner);
        let closed = Arc::clone(&self.closed);
        let session_id = self.session_id.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let mut inner = inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let reply = inner.transport.call("setupBrowserAct", fields, timeout + RPC_GRACE);
            if let Ok(reply) = &reply {
                if reply.closed_sessions.contains(&session_id) {
                    closed.store(true, Ordering::SeqCst);
                }
            }
            reply
        })
        .await
        .map_err(|e| BrowserError::Navigation(format!("the setup window task failed: {e}")))?;
        match outcome {
            Ok(reply) => Ok(reply.result),
            Err(error) => {
                let mapped = browser_error(&error, locator);
                if mapped == BrowserError::WindowClosed {
                    self.closed.store(true, Ordering::SeqCst);
                }
                Err(mapped)
            }
        }
    }

    fn wire(locator: &Locator) -> Result<Value, BrowserError> {
        locator.wire().map_err(|why| BrowserError::Refused(locator.to_string(), why))
    }

    fn parse<T: serde::de::DeserializeOwned>(value: Value, what: &str) -> Result<T, BrowserError> {
        serde_json::from_value(value).map_err(|_| {
            BrowserError::Navigation(format!("the automation host sent a malformed {what}"))
        })
    }
}

impl Drop for ElectronSetupBrowser {
    fn drop(&mut self) {
        // A window never outlives its browser object: stop the host (which
        // closes the window) and delete a throw-away profile.
        if let Ok(mut inner) = self.inner.lock() {
            inner.transport.shutdown();
        }
    }
}

#[async_trait::async_trait]
impl SetupBrowser for ElectronSetupBrowser {
    fn window_mode(&self) -> WindowMode {
        WindowMode::VisibleManaged
    }

    async fn goto(&self, url: &str) -> Result<PageSnapshot, BrowserError> {
        let value = self.act("goto", json!({ "url": url }), ACTION_TIMEOUT, None).await?;
        Self::parse(value, "page snapshot")
    }

    async fn fill(&self, locator: &Locator, value: &str) -> Result<(), BrowserError> {
        let fields = json!({ "locator": Self::wire(locator)?, "value": value });
        self.act("fill", fields, ACTION_TIMEOUT, Some(locator)).await.map(|_| ())
    }

    async fn check(&self, locator: &Locator) -> Result<(), BrowserError> {
        let fields = json!({ "locator": Self::wire(locator)? });
        self.act("check", fields, ACTION_TIMEOUT, Some(locator)).await.map(|_| ())
    }

    async fn select(&self, locator: &Locator, value: &str) -> Result<(), BrowserError> {
        let fields = json!({ "locator": Self::wire(locator)?, "value": value });
        self.act("select", fields, ACTION_TIMEOUT, Some(locator)).await.map(|_| ())
    }

    async fn click(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError> {
        let fields = json!({ "locator": Self::wire(locator)? });
        let value = self.act("click", fields, ACTION_TIMEOUT, Some(locator)).await?;
        Self::parse(value, "page snapshot")
    }

    async fn press_enter(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError> {
        let fields = json!({ "locator": Self::wire(locator)?, "key": "Enter" });
        let value = self.act("press", fields, ACTION_TIMEOUT, Some(locator)).await?;
        Self::parse(value, "page snapshot")
    }

    async fn snapshot(&self) -> Result<PageSnapshot, BrowserError> {
        let value = self.act("snapshot", json!({}), ACTION_TIMEOUT, None).await?;
        Self::parse(value, "page snapshot")
    }

    async fn wait_for(&self, locator: &Locator, timeout: Duration) -> Result<bool, BrowserError> {
        let fields = json!({ "locator": Self::wire(locator)? });
        let timeout = timeout.max(Duration::from_millis(100));
        let value = self.act("waitFor", fields, timeout, Some(locator)).await?;
        Ok(value.get("found").and_then(Value::as_bool).unwrap_or(false))
    }

    async fn query(&self, locator: &Locator) -> Result<Vec<ElementInfo>, BrowserError> {
        let fields = json!({ "locator": Self::wire(locator)? });
        let value = self.act("query", fields, ACTION_TIMEOUT, Some(locator)).await?;
        // More matches than one query reports: the reader must not see a
        // part of the list as the whole of it.
        if value.get("truncated").and_then(Value::as_bool) == Some(true) {
            return Err(BrowserError::TooMany(locator.to_string()));
        }
        Self::parse(
            value.get("elements").cloned().unwrap_or(Value::Null),
            "query result",
        )
    }

    async fn bring_to_front(&self) -> Result<(), BrowserError> {
        self.act("bringToFront", json!({}), ACTION_TIMEOUT, None).await.map(|_| ())
    }

    async fn verify_visible(&self) -> Result<VisibilityEvidence, BrowserError> {
        let value = self.act("verifyVisible", json!({}), ACTION_TIMEOUT, None).await?;
        Self::parse(value, "visibility evidence")
    }

    async fn outline(&self) -> Result<Outline, BrowserError> {
        let value = self.act("outline", json!({}), ACTION_TIMEOUT, None).await?;
        Self::parse(value, "outline")
    }

    async fn read_text(&self, reference: &ElementRef) -> Result<(String, bool), BrowserError> {
        let value = self
            .act(
                "readText",
                json!({ "ref": reference }),
                ACTION_TIMEOUT,
                None,
            )
            .await
            .map_err(|e| with_reference(e, reference))?;
        let text = value.get("text").and_then(Value::as_str).ok_or_else(|| {
            BrowserError::Navigation("the automation host sent a malformed text".to_string())
        })?;
        let truncated = value.get("truncated").and_then(Value::as_bool).unwrap_or(true);
        Ok((text.to_string(), truncated))
    }

    async fn act_on(
        &self,
        reference: &ElementRef,
        action: &RefAction,
    ) -> Result<PageSnapshot, BrowserError> {
        // The value (a slot's value or the confirmation code) travels in the
        // request only; nothing here logs it.
        let mut fields = json!({ "ref": reference, "refAction": action.name() });
        match action {
            RefAction::Fill(value) | RefAction::Select(value) => fields["value"] = json!(value),
            RefAction::Click | RefAction::PressEnter | RefAction::Check(_) => {}
        }
        let value = self
            .act("refAct", fields, ACTION_TIMEOUT, None)
            .await
            .map_err(|e| with_reference(e, reference))?;
        Self::parse(value, "page snapshot")
    }

    async fn find_text(&self, needle: &str) -> Result<Vec<FoundText>, BrowserError> {
        let value = self
            .act(
                "findText",
                json!({ "needle": needle }),
                ACTION_TIMEOUT,
                None,
            )
            .await?;
        Self::parse(
            value.get("found").cloned().unwrap_or(Value::Null),
            "text search result",
        )
    }
}

/// `error` naming `reference` instead of "the page" (a stale reference).
fn with_reference(error: BrowserError, reference: &ElementRef) -> BrowserError {
    match error {
        BrowserError::StaleReference(_) => BrowserError::StaleReference(reference.to_string()),
        BrowserError::WrongElement(_) => BrowserError::WrongElement(reference.to_string()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    //! # Fakes, and why each is justified
    //!
    //! * **The automation host** is [`RecordingTransport`], which records the
    //!   requests the backend sends and answers with scripted results. The
    //!   real host needs Electron, a Chromium binary and a display; what this
    //!   test checks is the CLI half of the contract — that no request can
    //!   ask for a hidden window, that failing evidence and missing displays
    //!   are refused before anything else happens, and that the inbound
    //!   address never reaches a log. The host half is tested in
    //!   `electron-app/src/main/__tests__/automation-rpc.test.ts`, and the
    //!   whole stack with a real browser in
    //!   `crates/ah-cli/tests/forwarding_setup_browser_m23.rs`.
    //! * **The environment** of the display check is an injected lookup, so
    //!   the test does not depend on (or change) the variables of the process
    //!   running it.

    use super::*;
    use std::sync::Mutex as StdMutex;

    type Log = Arc<StdMutex<Vec<(String, Value)>>>;

    /// The recording stand-in for the automation host (module header).
    struct RecordingTransport {
        log: Log,
        evidence: Vec<Value>,
        shutdowns: Arc<AtomicBool>,
    }

    impl SetupBrowserTransport for RecordingTransport {
        fn call(
            &mut self,
            method: &str,
            params: Value,
            _timeout: Duration,
        ) -> Result<SetupRpcReply> {
            self.log.lock().unwrap().push((method.to_string(), params.clone()));
            let result = match method {
                "setupBrowserOpen" => json!({
                    "sessionId": "setup-fixture",
                    "evidence": self.evidence.first().cloned().unwrap_or(Value::Null),
                }),
                "setupBrowserAct" => match params["action"].as_str() {
                    Some("snapshot") => {
                        json!({ "url": "https://mail.google.com/", "headings": [] })
                    }
                    Some("verifyVisible") => self.evidence.last().cloned().unwrap_or(Value::Null),
                    _ => json!({}),
                },
                _ => json!({}),
            };
            Ok(SetupRpcReply {
                result,
                closed_sessions: Vec::new(),
            })
        }

        fn shutdown(&mut self) {
            self.shutdowns.store(true, Ordering::SeqCst);
        }
    }

    fn evidence(window_state: &str, width: u32, visibility: &str, restored: bool) -> Value {
        json!({
            "headed": true,
            "windowState": window_state,
            "width": width,
            "height": 800,
            "visibilityState": visibility,
            "restoreAttempted": restored,
            "bounds": { "left": 40, "top": 30, "width": width, "height": 800 },
            "workAreas": [{ "left": 0, "top": 0, "width": 1920, "height": 1050 }],
            "placement": "global",
            "product": "Chrome/141.0.7390.54",
            "userAgent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36",
        })
    }

    fn transport(evidence: Vec<Value>) -> (Box<RecordingTransport>, Log, Arc<AtomicBool>) {
        let log: Log = Arc::default();
        let shutdowns = Arc::new(AtomicBool::new(false));
        (
            Box::new(RecordingTransport {
                log: Arc::clone(&log),
                evidence,
                shutdowns: Arc::clone(&shutdowns),
            }),
            log,
            shutdowns,
        )
    }

    fn request() -> Value {
        open_request(
            MailProvider::ConsumerGmail,
            &PlaybookTarget::Production,
            "https://mail.google.com/mail/u/0/#settings/fwdandpop",
            Path::new("/usr/bin/chromium"),
            Path::new("/run/user/1000/agent-harbor/forwarding-setup/x/browser"),
        )
    }

    /// CM5 part A2: the production backend cannot be made to hide its window.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_production_setup_browser_refuses_hidden_mode() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-cli-test_production_setup_browser_refuses_hidden_mode-{}.log",
            std::process::id()
        ));
        let mut test_log = String::new();

        // The open request has no headless, offscreen or argument field, and
        // stays on the provider's origins.
        let open = request();
        let keys: Vec<&str> = open.as_object().unwrap().keys().map(String::as_str).collect();
        for forbidden in [
            "headless",
            "headed",
            "offscreen",
            "args",
            "ignoreDefaultArgs",
        ] {
            assert!(!keys.contains(&forbidden), "{forbidden} in {keys:?}");
        }
        assert_eq!(open["settingsOrigins"], json!(["https://mail.google.com"]));
        assert_eq!(
            open["dialogOrigins"],
            json!(["https://mail-settings.google.com"])
        );

        // Displays: a production target needs the operator's display; none,
        // or Agent Harbor's own nested compositor, is refused, and the
        // hermetic display (which may start the nested compositor) is never
        // used for production.
        let production = PlaybookTarget::Production;
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
        };
        #[cfg(target_os = "linux")]
        {
            for (pairs, case) in [
                (&[][..], "no display"),
                (
                    &[("WAYLAND_DISPLAY", "ah-4242-0-wl")][..],
                    "the nested weston compositor",
                ),
                (
                    &[
                        ("WAYLAND_DISPLAY", "wayland-3"),
                        ("AH_NESTED_WAYLAND_DISPLAY", "wayland-3"),
                    ][..],
                    "the nested sway compositor",
                ),
                (
                    &[(
                        "WAYLAND_DISPLAY",
                        "/run/user/1000/ah-desktop-Ab12Cd/wayland-1",
                    )][..],
                    "an ah desktop session's headless sway",
                ),
            ] {
                let error = setup_display(&production, SetupDisplay::Operator, &env(pairs))
                    .map(|_| ())
                    .expect_err(case);
                test_log.push_str(&format!("{case}: {error}\n"));
                assert_eq!(error.code(), "no-visible-display", "{case}");
            }
            for pairs in [
                &[("DISPLAY", ":0")][..],
                &[("WAYLAND_DISPLAY", "wayland-0")][..],
            ] {
                assert!(setup_display(&production, SetupDisplay::Operator, &env(pairs)).is_ok());
            }
        }
        assert_eq!(
            setup_display(&production, SetupDisplay::Hermetic, &env(&[]))
                .map(|_| ())
                .expect_err("hermetic display for production")
                .code(),
            "no-visible-display"
        );

        // Evidence: a visible window opens; minimized, too small or hidden
        // (after the host's one restore attempt) is refused, and the window
        // is closed again before anything else happens.
        let (visible, log, _) = transport(vec![evidence("normal", 1280, "visible", false)]);
        let browser = ElectronSetupBrowser::open_with(visible, request(), &production, None, None)
            .expect("a visible window opens");
        assert_eq!(browser.window_mode(), WindowMode::VisibleManaged);
        assert!(browser.evidence().is_visible());
        assert_eq!(log.lock().unwrap().len(), 1);
        for (bad, case) in [
            (evidence("minimized", 1280, "visible", true), "minimized"),
            (evidence("normal", 200, "visible", true), "too small"),
            (evidence("normal", 1280, "hidden", true), "hidden page"),
        ] {
            let (fake, log, shutdowns) = transport(vec![bad]);
            let error = ElectronSetupBrowser::open_with(fake, request(), &production, None, None)
                .map(|_| ())
                .expect_err(case);
            let code = error.downcast_ref::<PlaybookError>().map(PlaybookError::code);
            test_log.push_str(&format!("{case}: {error:#}\n"));
            assert_eq!(code, Some("window-not-visible"), "{case}");
            let calls: Vec<String> = log.lock().unwrap().iter().map(|(m, _)| m.clone()).collect();
            assert_eq!(calls, ["setupBrowserOpen", "setupBrowserClose"], "{case}");
            assert!(
                shutdowns.load(Ordering::SeqCst),
                "{case}: the host is stopped"
            );
        }

        // Secrets: the inbound address travels in `fill` and is never
        // logged; the runner's evidence check goes through verifyVisible.
        let inbound = "owner.login-fixturesecret@mail.example.test";
        browser.fill(&Locator::role_any("textbox"), inbound).await.expect("fill");
        let filled = log.lock().unwrap().last().cloned().unwrap();
        assert_eq!(filled.1["action"], "fill");
        assert_eq!(filled.1["value"], inbound);
        assert_eq!(filled.1["locator"], json!({ "role": "textbox" }));
        assert!(browser.verify_visible().await.unwrap().is_visible());
        assert!(!format!("{browser:?}").contains(inbound));
        // A CSS locator (mock only) never reaches the host.
        assert!(matches!(
            browser.check(&Locator::attr("input", "name", "x")).await,
            Err(BrowserError::Refused(..))
        ));
        let outcome = browser.close().await;
        assert!(outcome.cleanup_warning.is_none());
        std::fs::write(&log_path, test_log).expect("write the test log");
    }

    /// The automation host refusing to launch (its pre-launch headed check),
    /// for `test_setup_browser_refuses_offscreen_window`.
    struct RefusingTransport {
        shutdowns: Arc<AtomicBool>,
    }

    impl SetupBrowserTransport for RefusingTransport {
        fn call(
            &mut self,
            _method: &str,
            _params: Value,
            _timeout: Duration,
        ) -> Result<SetupRpcReply> {
            Err(anyhow::Error::new(
                crate::cloud_coding::AutomationRpcError {
                    code: -32001,
                    message: "the environment variable CHROMIUM_FLAGS asks for a headless browser"
                        .to_string(),
                    data: Some(json!({ "browserError": "window-not-visible" })),
                },
            ))
        }

        fn shutdown(&mut self) {
            self.shutdowns.store(true, Ordering::SeqCst);
        }
    }

    /// CM5 part B (spec § 4, "Visible-window hardening"): the CLI recomputes
    /// the on-screen rule and the headless check from the host's raw
    /// numbers and strings, whatever the host concluded, and refuses a
    /// production window that fails them before anything is created.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_setup_browser_refuses_offscreen_window() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-cli-test_setup_browser_refuses_offscreen_window-{}.log",
            std::process::id()
        ));
        let mut test_log = String::new();
        let production = PlaybookTarget::Production;
        let with = |changes: Value| {
            let mut value = evidence("normal", 1280, "visible", true);
            for (key, field) in changes.as_object().unwrap() {
                value[key] = field.clone();
            }
            value
        };
        let off_screen = json!({
            "bounds": { "left": -6000, "top": -6000, "width": 1280, "height": 800 },
            "moved": true,
            "onScreen": true,
        });

        // The rule itself: an overlap of 400 x 300 with one work area.
        let parse = |value: Value| serde_json::from_value::<VisibilityEvidence>(value).unwrap();
        assert!(parse(evidence("normal", 1280, "visible", false)).is_visible());
        for (bounds, visible) in [
            (
                json!({ "left": 1520, "top": 750, "width": 1280, "height": 800 }),
                true,
            ),
            (
                json!({ "left": 1521, "top": 750, "width": 1280, "height": 800 }),
                false,
            ),
            (
                json!({ "left": 1520, "top": 751, "width": 1280, "height": 800 }),
                false,
            ),
            (
                json!({ "left": -880, "top": 0, "width": 1280, "height": 800 }),
                true,
            ),
            (
                json!({ "left": 2000, "top": 0, "width": 1280, "height": 800 }),
                false,
            ),
        ] {
            let evidence = parse(with(json!({ "bounds": bounds })));
            assert_eq!(evidence.is_visible(), visible, "{bounds}");
        }
        // The page's screen is the fallback when the host reports no display.
        let fallback = parse(with(json!({
            "workAreas": [],
            "pageScreen": { "left": 0, "top": 0, "width": 1920, "height": 1080 },
        })));
        assert!(fallback.is_visible());
        let no_screen = parse(with(json!({ "workAreas": [] })));
        assert!(!no_screen.is_visible());
        // A host that omits the new fields fails closed.
        let old_host = json!({
            "headed": true, "windowState": "normal", "width": 1280, "height": 800,
            "visibilityState": "visible", "restoreAttempted": false,
        });
        assert!(!parse(old_host).is_visible());

        // Off every screen after the host's repair (and whatever the host
        // concluded): refused, the window closed, the host stopped.
        let mut cases = vec![
            (with(off_screen.clone()), "outside every screen"),
            (
                with(json!({ "product": "HeadlessChrome/141.0.7390.54" })),
                "runs headless",
            ),
            (
                with(json!({
                    "userAgent": "Mozilla/5.0 (X11; Linux x86_64) HeadlessChrome/141.0.0.0 Safari/537.36"
                })),
                "runs headless",
            ),
        ];
        cases.push((
            with(json!({ "product": null })),
            "did not report its version",
        ));
        for (bad, expected) in cases {
            let (fake, log, shutdowns) = transport(vec![bad]);
            let error = ElectronSetupBrowser::open_with(fake, request(), &production, None, None)
                .map(|_| ())
                .expect_err(expected);
            let message = format!("{error:#}");
            test_log.push_str(&format!("{expected}: {message}\n"));
            assert_eq!(
                error.downcast_ref::<PlaybookError>().map(PlaybookError::code),
                Some("window-not-visible"),
                "{message}"
            );
            assert!(message.contains(expected), "{message}");
            let calls: Vec<String> = log.lock().unwrap().iter().map(|(m, _)| m.clone()).collect();
            assert_eq!(calls, ["setupBrowserOpen", "setupBrowserClose"]);
            assert!(shutdowns.load(Ordering::SeqCst));
        }
        // The message names coordinates and screen sizes (not secret).
        let off = parse(with(off_screen.clone()));
        let why = off.failure().unwrap();
        assert!(why.contains("-6000") && why.contains("1920x1050"), "{why}");

        // A compositor-placed window (Wayland) is not subject to the rule.
        let compositor = with(json!({
            "placement": "compositor",
            "bounds": { "left": -6000, "top": -6000, "width": 1280, "height": 800 },
        }));
        // ... but only where the host runs under Wayland: the CLI does not
        // take the placement on the host's word.
        assert!(!compositor_placement_possible(None, None));
        assert!(!compositor_placement_possible(None, Some("  ")));
        assert_eq!(
            compositor_placement_possible(Some("wayland-1"), None),
            cfg!(target_os = "linux")
        );
        assert_eq!(
            compositor_placement_possible(None, Some("wayland-0")),
            cfg!(target_os = "linux")
        );
        #[cfg(target_os = "linux")]
        {
            let (fake, _, _) = transport(vec![compositor.clone()]);
            let browser = ElectronSetupBrowser::open_with(
                fake,
                request(),
                &production,
                Some(DisplaySession::for_test_wayland("wayland-ah-test")),
                None,
            )
            .expect("compositor placement passes the on-screen rule under Wayland");
            assert!(browser.close().await.cleanup_warning.is_none());
        }
        // Without a Wayland socket in the host's environment the claim is
        // refused. (The inherited variable is the developer's own session;
        // the decision itself is asserted above, unconditionally.)
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            let (fake, log, _) = transport(vec![compositor]);
            let error = ElectronSetupBrowser::open_with(fake, request(), &production, None, None)
                .map(|_| ())
                .expect_err("compositor placement without Wayland");
            test_log.push_str(&format!("compositor without wayland: {error:#}\n"));
            assert_eq!(
                error.downcast_ref::<PlaybookError>().map(PlaybookError::code),
                Some("window-not-visible")
            );
            let calls: Vec<String> = log.lock().unwrap().iter().map(|(m, _)| m.clone()).collect();
            assert_eq!(calls, ["setupBrowserOpen", "setupBrowserClose"]);
        }

        // The host's pre-launch refusal keeps its code.
        let shutdowns = Arc::new(AtomicBool::new(false));
        let error = ElectronSetupBrowser::open_with(
            Box::new(RefusingTransport {
                shutdowns: Arc::clone(&shutdowns),
            }),
            request(),
            &production,
            None,
            None,
        )
        .map(|_| ())
        .expect_err("refused before launch");
        test_log.push_str(&format!("pre-launch: {error:#}\n"));
        assert_eq!(
            error.downcast_ref::<PlaybookError>().map(PlaybookError::code),
            Some("window-not-visible")
        );
        assert!(format!("{error:#}").contains("CHROMIUM_FLAGS"));
        assert!(shutdowns.load(Ordering::SeqCst));

        // A query the host truncated is never read as the whole list.
        struct Truncating;
        impl SetupBrowserTransport for Truncating {
            fn call(&mut self, method: &str, _: Value, _: Duration) -> Result<SetupRpcReply> {
                let result = match method {
                    "setupBrowserOpen" => json!({
                        "sessionId": "s",
                        "evidence": evidence("normal", 1280, "visible", false),
                    }),
                    _ => json!({ "elements": [], "truncated": true }),
                };
                Ok(SetupRpcReply {
                    result,
                    closed_sessions: Vec::new(),
                })
            }
            fn shutdown(&mut self) {}
        }
        let browser = ElectronSetupBrowser::open_with(
            Box::new(Truncating),
            request(),
            &production,
            None,
            None,
        )
        .unwrap();
        assert!(matches!(
            browser.query(&Locator::role_any("row")).await,
            Err(BrowserError::TooMany(_))
        ));
        let _ = browser.close().await;
        std::fs::write(&log_path, test_log).expect("write the test log");
    }

    /// The trace of a setup call names its method and id, never its
    /// parameters (the full-request trace of other calls is bypassed).
    #[test]
    #[serial_test::parallel(env)]
    fn setup_calls_trace_method_and_id_only() {
        let source = include_str!("../cloud_coding.rs");
        let untraced = source
            .split("fn send_rpc_request_untraced")
            .nth(1)
            .and_then(|rest| rest.split("\n    }\n").next())
            .expect("the untraced send exists");
        assert!(untraced.contains("trace!(method, id"));
        assert!(!untraced.contains("request_json,") && !untraced.contains("%request_json"));
        let call = source
            .split("fn call_setup_browser(")
            .nth(1)
            .and_then(|rest| rest.split("\n    }\n").next())
            .expect("the setup call exists");
        assert!(call.contains("send_rpc_request_untraced"));
        assert!(!call.contains("trace!"), "received lines are not traced");
    }
}
