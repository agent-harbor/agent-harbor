// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browser legs of hard-credential enrollment (Credential-Automation
//! **M17**, `specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5 and
//! "M17 implementation notes"): a real Chromium driven over the Chrome
//! DevTools Protocol.
//!
//! * [`CdpBrowser`] launches Chromium with `--remote-debugging-pipe` and
//!   speaks CDP over that pipe pair (file descriptors 3 and 4 of the child,
//!   NUL-delimited JSON messages; see the [`--remote-debugging-pipe`][pipe]
//!   switch). The pipe, unlike `--remote-debugging-port`, opens no TCP
//!   listener another local process could attach to while the browser holds
//!   a freshly created passkey private key.
//! * [`CdpPasskeyCeremony`] is the production [`PasskeyCeremony`]: it installs
//!   a CTAP2 **virtual authenticator** in the page
//!   ([`WebAuthn.addVirtualAuthenticator`][va]), lets the provider's own
//!   "add a passkey" page run `navigator.credentials.create()` at the
//!   provider origin, exports the new credential
//!   ([`WebAuthn.getCredentials`][gc], which returns its private key as
//!   PKCS#8) and removes the authenticator again, so the browser keeps no copy.
//!   The enrollment driver seals what it returns as a `SoftTokenCredential`.
//! * [`CdpTotpSetup`] is the production [`TotpSetupCeremony`]: it reads the
//!   seed from the provider's "set up an authenticator app" step (the
//!   `otpauth://` URI, [Key Uri Format][kuf], or the displayed setup key) and
//!   submits the confirmation code the driver derives from the sealed seed.
//!
//! Which elements to read and click is described per provider by
//! [`PasskeyEnrollmentPage`] and [`TotpSetupPage`] (CSS selectors), the same
//! way [`crate::login_driver::LoginPageContract`] describes a login page.
//!
//! # Secrets
//!
//! A passkey private key or a TOTP seed crosses the CDP pipe once. Every raw
//! CDP message is held in a [`Zeroizing`] buffer and wiped when dropped, the
//! values extracted from it are moved into [`Zeroizing`] containers, and no
//! log line or error message carries one: errors name the CDP method and the
//! browser's error text, page outcomes name the selector that matched.
//!
//! [pipe]: https://peter.sh/experiments/chromium-command-line-switches/#remote-debugging-pipe
//! [va]: https://chromedevtools.github.io/devtools-protocol/tot/WebAuthn/#method-addVirtualAuthenticator
//! [gc]: https://chromedevtools.github.io/devtools-protocol/tot/WebAuthn/#method-getCredentials
//! [kuf]: https://github.com/google/google-authenticator/wiki/Key-Uri-Format

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::enrollment::{
    CreatedPasskey, PasskeyCeremony, PasskeyCeremonyRequest, TotpSetupCeremony,
};
use crate::error::{Error, Result};
use crate::two_factor::ManagedPasskeyCredential;

/// How long one CDP command may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// How often page conditions are polled.
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// How long a closing browser may take to exit before it is killed.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

fn browser_error(what: impl std::fmt::Display) -> Error {
    Error::LoginFlow(format!("enrollment browser: {what}"))
}

// ---------------------------------------------------------------------------
// Launch configuration
// ---------------------------------------------------------------------------

/// Whether the enrollment browser shows a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserWindow {
    /// A normal window on the operator's display: the developer sees the
    /// provider's page and approves the step ("add passkey", "turn on 2FA").
    Headed,
    /// No window (`--headless=new`). The WebAuthn virtual authenticator and
    /// the page behave the same; used where nobody watches (hermetic tests,
    /// a playbook the provider's terms allow to run unattended).
    Headless,
}

/// How to launch the enrollment browser.
#[derive(Debug, Clone)]
pub struct ChromiumLaunch {
    /// The Chromium-family executable.
    pub executable: PathBuf,
    /// The user-data directory (the caller owns it: a throw-away `0700`
    /// directory, or the account's Agent Browser Profile so the provider
    /// session signed in there is reused).
    pub user_data_dir: PathBuf,
    /// Headed or headless.
    pub window: BrowserWindow,
    /// Where the browser's stderr goes (`None`: discarded). Chromium logs
    /// URLs there, never page content.
    pub stderr_log: Option<PathBuf>,
    /// Extra command-line switches (e.g. `--no-sandbox` where the host has
    /// no user namespaces).
    pub extra_args: Vec<String>,
}

impl ChromiumLaunch {
    /// A launch of `executable` over `user_data_dir`.
    pub fn new(
        executable: impl Into<PathBuf>,
        user_data_dir: impl Into<PathBuf>,
        window: BrowserWindow,
    ) -> Self {
        Self {
            executable: executable.into(),
            user_data_dir: user_data_dir.into(),
            window,
            stderr_log: None,
            extra_args: Vec::new(),
        }
    }

    /// Find a Chromium-family executable: `AH_CHROMIUM_EXECUTABLE`, then the
    /// Playwright / Puppeteer variables the development shell exports, then
    /// `chromium`, `chromium-browser`, `google-chrome-stable`,
    /// `google-chrome` on `PATH`.
    pub fn find_executable() -> Option<PathBuf> {
        for var in [
            "AH_CHROMIUM_EXECUTABLE",
            "PLAYWRIGHT_CHROMIUM_EXECUTABLE",
            "PUPPETEER_EXECUTABLE_PATH",
        ] {
            if let Some(path) = std::env::var_os(var).map(PathBuf::from) {
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path).find_map(|dir| {
            [
                "chromium",
                "chromium-browser",
                "google-chrome-stable",
                "google-chrome",
            ]
            .iter()
            .map(|name| dir.join(name))
            .find(|candidate| candidate.is_file())
        })
    }

    #[cfg(any(unix, test))]
    fn args(&self) -> Vec<String> {
        let mut args = vec![
            "--remote-debugging-pipe".to_string(),
            format!("--user-data-dir={}", self.user_data_dir.display()),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            // Keep the automation browser quiet: no component updates,
            // sync or background requests of its own.
            "--disable-background-networking".to_string(),
            "--disable-component-update".to_string(),
            "--disable-sync".to_string(),
            // The store `ah desktop login-session` signs an Agent Browser
            // Profile in with (`real_chromium_command`): the profile's
            // cookies are encrypted under it, so any other store would leave
            // the enrollment browser signed out. It also keeps the browser
            // off the OS keyring, whose unlock prompt (a locked login
            // keyring) otherwise stalls every http(s) navigation.
            "--password-store=basic".to_string(),
        ];
        if self.window == BrowserWindow::Headless {
            args.push("--headless=new".to_string());
        }
        args.extend(self.extra_args.iter().cloned());
        args.push("about:blank".to_string());
        args
    }
}

// ---------------------------------------------------------------------------
// CDP over the debugging pipe
// ---------------------------------------------------------------------------

/// One raw CDP message, wiped when dropped.
type RawMessage = Zeroizing<Vec<u8>>;

/// The id of a CDP reply (events carry none).
#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    id: Option<u64>,
}

/// A CDP reply's error member.
#[derive(Deserialize)]
struct ReplyError {
    #[serde(default)]
    message: String,
}

/// A CDP reply: `result` typed by the caller.
#[derive(Deserialize)]
struct Reply<T> {
    // A missing `result` is `None` (serde's rule for `Option` fields).
    result: Option<T>,
    #[serde(default)]
    error: Option<ReplyError>,
}

/// The two ends of the debugging pipe.
struct Pipe {
    commands: std::io::PipeWriter,
    replies: std::sync::mpsc::Receiver<RawMessage>,
}

/// A Chromium driven over CDP, attached to one page.
///
/// Every method blocks; the async ceremonies call them on the blocking pool.
pub struct CdpBrowser {
    pipe: Mutex<Pipe>,
    child: Mutex<std::process::Child>,
    next_id: AtomicU64,
    /// The flattened session of the page target.
    session_id: String,
    /// Whether the browser shows a window (a headless page has no real
    /// focus, which WebAuthn requires; see [`Self::focus_page`]).
    window: BrowserWindow,
}

impl std::fmt::Debug for CdpBrowser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdpBrowser").finish_non_exhaustive()
    }
}

/// The created virtual authenticator.
#[derive(Debug, Clone)]
pub struct VirtualAuthenticator {
    id: String,
}

/// A credential exported from a virtual authenticator.
pub struct ExportedCredential {
    /// The credential id bytes.
    pub credential_id: Vec<u8>,
    /// The relying-party id it is scoped to.
    pub rp_id: String,
    /// The private key, PKCS#8 DER.
    pub private_key_pkcs8_der: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for ExportedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportedCredential")
            .field("rp_id", &self.rp_id)
            .field("private_key_pkcs8_der", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl CdpBrowser {
    /// Launch Chromium per `launch` and attach to its first page.
    #[cfg(unix)]
    pub fn launch(launch: &ChromiumLaunch) -> Result<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        // Both pipes are close-on-exec: only the copies `pre_exec` places on
        // fds 3 and 4 reach the browser.
        let (child_commands, commands) = std::io::pipe().map_err(browser_error)?;
        let (replies_reader, child_replies) = std::io::pipe().map_err(browser_error)?;
        let child_read = child_commands.as_raw_fd();
        let child_write = child_replies.as_raw_fd();

        let stderr = match &launch.stderr_log {
            Some(path) => Stdio::from(std::fs::File::create(path).map_err(browser_error)?),
            None => Stdio::null(),
        };
        let mut command = Command::new(&launch.executable);
        command
            .args(launch.args())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);
        // SAFETY: the closure runs in the forked child before exec and only
        // calls the async-signal-safe `fcntl` and `dup2`. It first moves both
        // descriptors above 9 (close-on-exec copies), so placing one on fd 3
        // can never clobber the other when it already is fd 3 or 4.
        unsafe {
            command.pre_exec(move || {
                let read = libc::fcntl(child_read, libc::F_DUPFD_CLOEXEC, 10);
                let write = libc::fcntl(child_write, libc::F_DUPFD_CLOEXEC, 10);
                if read < 0 || write < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::dup2(read, 3) < 0 || libc::dup2(write, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().map_err(|e| {
            browser_error(format!("cannot start {}: {e}", launch.executable.display()))
        })?;
        // The parent's copies of the child's ends: the reader sees EOF when
        // the browser exits only once these are closed.
        drop(child_commands);
        drop(child_replies);

        let (tx, rx) = std::sync::mpsc::channel::<RawMessage>();
        std::thread::Builder::new()
            .name("ah-enrollment-cdp".to_string())
            .spawn(move || read_messages(replies_reader, tx))
            .map_err(browser_error)?;

        let mut browser = Self {
            pipe: Mutex::new(Pipe {
                commands,
                replies: rx,
            }),
            child: Mutex::new(child),
            next_id: AtomicU64::new(1),
            session_id: String::new(),
            window: launch.window,
        };
        match browser.attach_to_page() {
            Ok(session_id) => {
                browser.session_id = session_id;
                Ok(browser)
            }
            Err(error) => {
                browser.kill();
                Err(error)
            }
        }
    }

    /// The debugging pipe needs fds 3 and 4 of a Unix child.
    #[cfg(not(unix))]
    pub fn launch(_launch: &ChromiumLaunch) -> Result<Self> {
        Err(browser_error(
            "the CDP enrollment browser is implemented on Unix hosts only",
        ))
    }

    #[cfg(unix)]
    fn attach_to_page(&self) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct TargetInfo {
            target_id: String,
            #[serde(rename = "type")]
            kind: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Targets {
            target_infos: Vec<TargetInfo>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Attached {
            session_id: String,
        }
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        // The first page target appears shortly after the browser starts.
        let target_id = loop {
            let targets: Targets = self.call(None, "Target.getTargets", json!({}))?;
            if let Some(page) = targets.target_infos.into_iter().find(|t| t.kind == "page") {
                break page.target_id;
            }
            if Instant::now() > deadline {
                return Err(browser_error("the browser opened no page"));
            }
            std::thread::sleep(POLL_INTERVAL);
        };
        let attached: Attached = self.call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
        )?;
        let session = Some(attached.session_id.as_str());
        self.call::<Value>(session, "Page.enable", json!({}))?;
        self.call::<Value>(session, "Runtime.enable", json!({}))?;
        Ok(attached.session_id)
    }

    /// Send one command and return its raw reply.
    fn call_raw(&self, session: Option<&str>, method: &str, params: Value) -> Result<RawMessage> {
        use std::io::Write;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = Value::String(session.to_string());
        }
        // The command may carry a value typed into the page (a TOTP code):
        // serialize into a buffer that is wiped.
        let mut bytes = Zeroizing::new(serde_json::to_vec(&message)?);
        drop(message);
        bytes.push(0);

        let pipe = self.pipe.lock().map_err(|_| browser_error("CDP pipe lock poisoned"))?;
        let mut writer = &pipe.commands;
        writer
            .write_all(&bytes)
            .and_then(|()| writer.flush())
            .map_err(|e| browser_error(format!("{method}: the browser closed the pipe ({e})")))?;
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let raw = pipe.replies.recv_timeout(remaining).map_err(|e| match e {
                std::sync::mpsc::RecvTimeoutError::Timeout => {
                    browser_error(format!("{method}: no reply within {COMMAND_TIMEOUT:?}"))
                }
                std::sync::mpsc::RecvTimeoutError::Disconnected => {
                    browser_error(format!("{method}: the browser exited"))
                }
            })?;
            // Events (no id) and stale replies are dropped, and wiped.
            if serde_json::from_slice::<Envelope>(&raw).ok().and_then(|e| e.id) == Some(id) {
                return Ok(raw);
            }
        }
    }

    /// Send one command and parse its `result` as `T`.
    fn call<T: DeserializeOwned>(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<T> {
        let raw = self.call_raw(session, method, params)?;
        let reply: Reply<T> = serde_json::from_slice(&raw)
            .map_err(|e| browser_error(format!("{method}: unexpected reply shape ({e})")))?;
        if let Some(error) = reply.error {
            return Err(browser_error(format!("{method} failed: {}", error.message)));
        }
        reply
            .result
            .ok_or_else(|| browser_error(format!("{method}: reply without a result")))
    }

    fn page_call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        self.call(Some(self.session_id.as_str()), method, params)
    }

    /// Evaluate `expression` in the page and return its JSON value. Runs with
    /// a user gesture, as the developer's click would.
    fn evaluate(&self, expression: &str) -> Result<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Evaluated {
            #[serde(default)]
            result: Option<RemoteObject>,
            #[serde(default)]
            exception_details: Option<Value>,
        }
        #[derive(Deserialize)]
        struct RemoteObject {
            #[serde(default)]
            value: Option<Value>,
        }
        let evaluated: Evaluated = self.page_call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": true,
            }),
        )?;
        if evaluated.exception_details.is_some() {
            // The details can quote page text; report only that it threw.
            return Err(browser_error("a page script threw"));
        }
        Ok(evaluated.result.and_then(|r| r.value).unwrap_or(Value::Null))
    }

    /// Navigate the page to `url` and wait until the new document has loaded.
    ///
    /// `Page.navigate` answers once the navigation commits, which can be
    /// before an earlier navigation (a form the page just submitted) has been
    /// superseded. So the current document is marked first, and the wait
    /// ends only in a document without the mark whose `readyState` is
    /// `complete`: a page script started in a document that is about to be
    /// replaced would otherwise be killed half-way (a WebAuthn ceremony
    /// included).
    pub fn navigate(&self, url: &str) -> Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Navigated {
            #[serde(default)]
            error_text: Option<String>,
        }
        // A document that is mid-unload may refuse the script; that only
        // means it is already going away.
        let _ = self.evaluate("window.__ahEnrollmentNavigation = true");
        let navigated: Navigated = self.page_call("Page.navigate", json!({ "url": url }))?;
        if let Some(error) = navigated.error_text.filter(|e| !e.is_empty()) {
            return Err(browser_error(format!("navigation failed: {error}")));
        }
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        loop {
            if let Ok(Value::Bool(true)) = self.evaluate(
                "window.__ahEnrollmentNavigation !== true && document.readyState === 'complete'",
            ) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(browser_error(format!(
                    "the page did not finish loading within {COMMAND_TIMEOUT:?}"
                )));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Give the page the focus a WebAuthn ceremony requires
    /// ([WebAuthn §5.1.3](https://www.w3.org/TR/webauthn-3/#sctn-createCredential)
    /// refuses `create()` in a document without focus): raise its tab and,
    /// for a headless browser, which never has OS focus, emulate it
    /// ([`Emulation.setFocusEmulationEnabled`](https://chromedevtools.github.io/devtools-protocol/tot/Emulation/#method-setFocusEmulationEnabled)).
    pub fn focus_page(&self) -> Result<()> {
        self.page_call::<Value>("Page.bringToFront", json!({}))?;
        if self.window == BrowserWindow::Headless {
            self.page_call::<Value>(
                "Emulation.setFocusEmulationEnabled",
                json!({ "enabled": true }),
            )?;
        }
        Ok(())
    }

    /// The page's current origin (`location.origin`).
    pub fn origin(&self) -> Result<String> {
        match self.evaluate("location.origin")? {
            Value::String(origin) => Ok(origin),
            _ => Err(browser_error("the page has no origin")),
        }
    }

    /// Wait until one of `selectors` matches an element, returning its index.
    /// Evaluation errors while a navigation replaces the document count as
    /// "not yet".
    pub fn wait_for_any(&self, selectors: &[&str], timeout: Duration) -> Result<usize> {
        let list = serde_json::to_string(selectors)?;
        let expression = format!("{list}.findIndex(s => document.querySelector(s) !== null)");
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Value::Number(n)) = self.evaluate(&expression) {
                if let Some(index) = n.as_i64().and_then(|i| usize::try_from(i).ok()) {
                    return Ok(index);
                }
            }
            if Instant::now() > deadline {
                return Err(browser_error(format!(
                    "none of {selectors:?} appeared within {timeout:?}"
                )));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Click the element `selector` matches.
    pub fn click(&self, selector: &str) -> Result<()> {
        let expression = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return false; \
             el.click(); return true; }})()",
            sel = serde_json::to_string(selector)?
        );
        match self.evaluate(&expression)? {
            Value::Bool(true) => Ok(()),
            _ => Err(browser_error(format!("no element matches {selector:?}"))),
        }
    }

    /// Type `value` into the input `selector` matches (sets it and fires
    /// `input` and `change`, as typing does).
    pub fn fill(&self, selector: &str, value: &str) -> Result<()> {
        let expression = Zeroizing::new(format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return false; \
             el.focus(); el.value = {val}; \
             el.dispatchEvent(new Event('input', {{ bubbles: true }})); \
             el.dispatchEvent(new Event('change', {{ bubbles: true }})); return true; }})()",
            sel = serde_json::to_string(selector)?,
            val = Zeroizing::new(serde_json::to_string(value)?).as_str(),
        ));
        match self.evaluate(&expression)? {
            Value::Bool(true) => Ok(()),
            _ => Err(browser_error(format!("no input matches {selector:?}"))),
        }
    }

    /// Read a property of the element `selector` matches (`textContent`,
    /// `href`, …) into a wiped buffer. `None` when nothing matches.
    pub fn read_property(
        &self,
        selector: &str,
        property: &str,
    ) -> Result<Option<Zeroizing<String>>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Evaluated {
            #[serde(default)]
            result: Option<StringObject>,
            #[serde(default)]
            exception_details: Option<Value>,
        }
        #[derive(Deserialize)]
        struct StringObject {
            #[serde(default)]
            value: Option<String>,
        }
        let expression = format!(
            "(() => {{ const el = document.querySelector({sel}); \
             if (!el) return null; const v = el[{prop}]; return v == null ? null : String(v); }})()",
            sel = serde_json::to_string(selector)?,
            prop = serde_json::to_string(property)?,
        );
        // Parsed straight from the wiped reply into a wiped string: the
        // value is a seed or a key URI.
        let raw = self.call_raw(
            Some(self.session_id.as_str()),
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
        )?;
        let reply: Reply<Evaluated> = serde_json::from_slice(&raw).map_err(|e| {
            browser_error(format!("Runtime.evaluate: unexpected reply shape ({e})"))
        })?;
        if let Some(error) = reply.error {
            return Err(browser_error(format!(
                "Runtime.evaluate failed: {}",
                error.message
            )));
        }
        let evaluated = reply.result.ok_or_else(|| browser_error("Runtime.evaluate: no result"))?;
        if evaluated.exception_details.is_some() {
            return Err(browser_error("a page script threw"));
        }
        Ok(evaluated.result.and_then(|r| r.value).map(Zeroizing::new))
    }

    /// Install a CTAP2 internal virtual authenticator that answers every
    /// ceremony with user presence and verification.
    pub fn add_virtual_authenticator(&self) -> Result<VirtualAuthenticator> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Added {
            authenticator_id: String,
        }
        self.page_call::<Value>("WebAuthn.enable", json!({ "enableUI": false }))?;
        let added: Added = self.page_call(
            "WebAuthn.addVirtualAuthenticator",
            json!({
                "options": {
                    "protocol": "ctap2",
                    "transport": "internal",
                    "hasResidentKey": true,
                    "hasUserVerification": true,
                    "isUserVerified": true,
                    "automaticPresenceSimulation": true,
                }
            }),
        )?;
        Ok(VirtualAuthenticator {
            id: added.authenticator_id,
        })
    }

    /// Export the credentials `authenticator` holds, private keys included.
    pub fn export_credentials(
        &self,
        authenticator: &VirtualAuthenticator,
    ) -> Result<Vec<ExportedCredential>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Credential {
            credential_id: String,
            #[serde(default)]
            rp_id: Option<String>,
            private_key: String,
        }
        #[derive(Deserialize)]
        struct Credentials {
            credentials: Vec<Credential>,
        }
        let raw = self.call_raw(
            Some(self.session_id.as_str()),
            "WebAuthn.getCredentials",
            json!({ "authenticatorId": authenticator.id }),
        )?;
        let reply: Reply<Credentials> = serde_json::from_slice(&raw).map_err(|e| {
            browser_error(format!(
                "WebAuthn.getCredentials: unexpected reply shape ({e})"
            ))
        })?;
        if let Some(error) = reply.error {
            return Err(browser_error(format!(
                "WebAuthn.getCredentials failed: {}",
                error.message
            )));
        }
        let credentials = reply
            .result
            .ok_or_else(|| browser_error("WebAuthn.getCredentials: no result"))?
            .credentials;
        // CDP encodes binary fields as standard base64.
        credentials
            .into_iter()
            .map(|credential| {
                let private_key = Zeroizing::new(credential.private_key);
                let private_key_pkcs8_der = Zeroizing::new(
                    data_encoding::BASE64
                        .decode(private_key.as_bytes())
                        .map_err(|_| browser_error("an exported private key is not base64"))?,
                );
                let credential_id = data_encoding::BASE64
                    .decode(credential.credential_id.as_bytes())
                    .map_err(|_| browser_error("an exported credential id is not base64"))?;
                Ok(ExportedCredential {
                    credential_id,
                    rp_id: credential.rp_id.unwrap_or_default(),
                    private_key_pkcs8_der,
                })
            })
            .collect()
    }

    /// Remove `authenticator` and every credential it holds from the browser.
    pub fn remove_virtual_authenticator(&self, authenticator: &VirtualAuthenticator) -> Result<()> {
        self.page_call::<Value>(
            "WebAuthn.removeVirtualAuthenticator",
            json!({ "authenticatorId": authenticator.id }),
        )?;
        Ok(())
    }

    /// Close the browser (`Browser.close`) and wait for it to exit, killing
    /// it if it does not.
    pub fn close(&self) -> Result<()> {
        let _ = self.call::<Value>(None, "Browser.close", json!({}));
        let deadline = Instant::now() + EXIT_TIMEOUT;
        let mut child = self.child.lock().map_err(|_| browser_error("child lock poisoned"))?;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return Ok(()),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL_INTERVAL),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(());
                }
            }
        }
    }

    fn kill(&self) {
        if let Ok(mut child) = self.child.lock() {
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

impl Drop for CdpBrowser {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Split the browser's output into NUL-delimited messages until EOF.
#[cfg(unix)]
fn read_messages(mut reader: std::io::PipeReader, tx: std::sync::mpsc::Sender<RawMessage>) {
    use std::io::Read;

    let mut pending: RawMessage = Zeroizing::new(Vec::new());
    let mut chunk = Zeroizing::new(vec![0u8; 64 * 1024]);
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        for &byte in &chunk[..n] {
            if byte == 0 {
                let message = std::mem::replace(&mut pending, Zeroizing::new(Vec::new()));
                if tx.send(message).is_err() {
                    return;
                }
            } else {
                pending.push(byte);
            }
        }
    }
}

/// The serialized origin (`scheme://host[:port]`) of `url`.
fn origin_of(url: &str) -> Result<String> {
    let parsed =
        url::Url::parse(url).map_err(|_| browser_error(format!("{url:?} is not a URL")))?;
    Ok(parsed.origin().ascii_serialization())
}

/// Refuse to continue unless the document `browser` shows is at `origin`
/// (an exact match of `location.origin`, which carries no user info or path
/// and includes a non-default port).
fn check_landed_origin(browser: &CdpBrowser, origin: &str, what: &str) -> Result<()> {
    let landed = browser.origin()?;
    if landed != origin {
        return Err(browser_error(format!(
            "the {what} page is at {landed}, not the provider origin {origin}"
        )));
    }
    Ok(())
}

/// The visible-window rule of browser enrollment, the same one the M23
/// forwarding playbooks follow (`specs/Email-Login-Link-Forwarding.md` § 4,
/// "Visible-window requirement"): a provider's pages run in a window the
/// developer sees, and [`BrowserWindow::Headless`] is accepted only when every
/// page `urls` names is on a loopback host (a hermetic mock).
pub fn check_window_policy(window: BrowserWindow, urls: &[&str]) -> Result<()> {
    if window == BrowserWindow::Headed {
        return Ok(());
    }
    for url in urls {
        let parsed =
            url::Url::parse(url).map_err(|_| browser_error(format!("{url:?} is not a URL")))?;
        if !crate::forwarding_setup::target::is_loopback_url(&parsed) {
            return Err(Error::Validation(format!(
                "a headless enrollment browser is allowed only against a loopback mock, not {}; \
                 enrollment at a provider runs in a visible window",
                parsed.origin().ascii_serialization()
            )));
        }
    }
    Ok(())
}

/// Run `f` on the blocking pool (every [`CdpBrowser`] call blocks).
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| browser_error(format!("the browser task failed: {e}")))?
}

// ---------------------------------------------------------------------------
// Passkey: CDP virtual authenticator at the provider origin
// ---------------------------------------------------------------------------

/// Where and how a provider's "add a passkey" step runs.
#[derive(Debug, Clone)]
pub struct PasskeyEnrollmentPage {
    /// The provider's passkey settings page (at the provider origin).
    pub url: String,
    /// The control that starts the ceremony. `Some`: AH clicks it (a
    /// playbook). `None`: the developer clicks it in the headed window.
    pub start: Option<String>,
    /// An element the provider shows once it accepted the new passkey.
    pub success: String,
    /// An element the provider shows when it refused it.
    pub failure: Option<String>,
    /// How long the step may take (the developer's approval included).
    pub timeout: Duration,
}

/// The production [`PasskeyCeremony`] (module documentation).
#[derive(Debug, Clone)]
pub struct CdpPasskeyCeremony {
    browser: Arc<CdpBrowser>,
    page: PasskeyEnrollmentPage,
}

impl CdpPasskeyCeremony {
    /// A ceremony on `page`, in `browser` (which holds the signed-in
    /// provider session).
    pub fn new(browser: Arc<CdpBrowser>, page: PasskeyEnrollmentPage) -> Self {
        Self { browser, page }
    }

    fn run(&self, rp_id: &str, origin: &str) -> Result<CreatedPasskey> {
        let browser = &self.browser;
        let page = &self.page;
        // The ceremony binds the credential to the page's origin: refuse to
        // run it anywhere but the provider's. The configured page must be
        // there, and so must the document the browser actually landed on
        // (a redirect may take it elsewhere).
        let configured = origin_of(&page.url)?;
        if configured != origin {
            return Err(browser_error(format!(
                "the passkey page {} is at {configured}, not the provider origin {origin}",
                page.url
            )));
        }
        browser.navigate(&page.url)?;
        let first: Vec<&str> =
            page.start.iter().map(String::as_str).chain([page.success.as_str()]).collect();
        browser.wait_for_any(&first, page.timeout)?;
        check_landed_origin(browser, origin, "passkey")?;

        // Only now, on the provider's page, does the browser get an
        // authenticator: no other origin ever had one to call.
        let authenticator = browser.add_virtual_authenticator()?;
        let result = self.run_with(&authenticator, rp_id, origin);
        // Whatever happened, the browser keeps no credential: the vault's
        // sealed copy is the only one.
        let removed = browser.remove_virtual_authenticator(&authenticator);
        let created = result?;
        removed?;
        Ok(created)
    }

    fn run_with(
        &self,
        authenticator: &VirtualAuthenticator,
        rp_id: &str,
        origin: &str,
    ) -> Result<CreatedPasskey> {
        let browser = &self.browser;
        let page = &self.page;
        browser.focus_page()?;
        if let Some(start) = &page.start {
            browser.click(start)?;
        }
        let mut outcomes = vec![page.success.as_str()];
        if let Some(failure) = &page.failure {
            outcomes.push(failure.as_str());
        }
        if browser.wait_for_any(&outcomes, page.timeout)? != 0 {
            return Err(Error::LoginFlow(format!(
                "the provider refused the passkey (page shows {:?})",
                outcomes[1]
            )));
        }
        // The success element must be the provider's own, not a page the
        // ceremony was navigated away to.
        check_landed_origin(browser, origin, "passkey")?;
        let mut exported: Vec<ExportedCredential> = browser
            .export_credentials(authenticator)?
            .into_iter()
            .filter(|credential| credential.rp_id == rp_id)
            .collect();
        if exported.len() != 1 {
            return Err(browser_error(format!(
                "expected one new credential for {rp_id}, the authenticator holds {}",
                exported.len()
            )));
        }
        let credential = exported.remove(0);
        let soft = ManagedPasskeyCredential::from_pkcs8_der(credential.private_key_pkcs8_der)
            .map_err(|e| browser_error(format!("the created credential is not ES256: {e}")))?;
        Ok(CreatedPasskey {
            credential_id: credential.credential_id,
            credential: soft,
            rp_id: rp_id.to_string(),
            origin: origin.to_string(),
        })
    }
}

#[async_trait]
impl PasskeyCeremony for CdpPasskeyCeremony {
    async fn create_passkey(&self, request: PasskeyCeremonyRequest<'_>) -> Result<CreatedPasskey> {
        let this = self.clone();
        let rp_id = request.rp_id.to_string();
        let origin = request.origin.to_string();
        blocking(move || this.run(&rp_id, &origin)).await
    }
}

// ---------------------------------------------------------------------------
// TOTP: seed capture from the provider's authenticator setup
// ---------------------------------------------------------------------------

/// Where and how a provider's "set up an authenticator app" step runs.
#[derive(Debug, Clone)]
pub struct TotpSetupPage {
    /// The provider origin the setup step must be at: the seed is read and
    /// the code submitted only on a page at this origin.
    pub origin: String,
    /// Navigate here first; `None` when the sign-in already landed on the
    /// step (a provider that prompts for 2FA setup during sign-in).
    pub url: Option<String>,
    /// An element whose `href` is the `otpauth://` URI (preferred: it names
    /// the algorithm, digits and period).
    pub otpauth_uri: Option<String>,
    /// An element whose text is the Base32 setup key.
    pub setup_key: Option<String>,
    /// The confirmation-code input.
    pub code_input: String,
    /// The control that submits the code.
    pub submit: String,
    /// An element the provider shows once TOTP is on.
    pub success: String,
    /// An element the provider shows when it refused the code.
    pub failure: Option<String>,
    /// How long each wait may take.
    pub timeout: Duration,
}

/// The production [`TotpSetupCeremony`] (module documentation).
#[derive(Debug, Clone)]
pub struct CdpTotpSetup {
    browser: Arc<CdpBrowser>,
    page: TotpSetupPage,
}

impl CdpTotpSetup {
    /// A setup on `page`, in `browser` (which is signing in to the provider).
    pub fn new(browser: Arc<CdpBrowser>, page: TotpSetupPage) -> Self {
        Self { browser, page }
    }

    fn read(&self) -> Result<Zeroizing<String>> {
        let browser = &self.browser;
        let page = &self.page;
        if let Some(url) = &page.url {
            let configured = origin_of(url)?;
            if configured != page.origin {
                return Err(browser_error(format!(
                    "the authenticator setup page {url} is at {configured}, not the provider \
                     origin {}",
                    page.origin
                )));
            }
            browser.navigate(url)?;
        }
        browser.wait_for_any(&[page.code_input.as_str()], page.timeout)?;
        check_landed_origin(browser, &page.origin, "authenticator setup")?;
        if let Some(selector) = &page.otpauth_uri {
            if let Some(uri) = browser.read_property(selector, "href")? {
                return seed_from_otpauth_uri(&uri);
            }
        }
        if let Some(selector) = &page.setup_key {
            if let Some(key) = browser.read_property(selector, "textContent")? {
                return normalize_setup_key(&key);
            }
        }
        Err(browser_error(
            "the authenticator setup shows neither a key URI nor a setup key",
        ))
    }

    fn submit(&self, code: &str) -> Result<()> {
        let browser = &self.browser;
        let page = &self.page;
        // The code goes only to the page the seed was read from.
        check_landed_origin(browser, &page.origin, "authenticator setup")?;
        browser.fill(&page.code_input, code)?;
        browser.click(&page.submit)?;
        let mut outcomes = vec![page.success.as_str()];
        if let Some(failure) = &page.failure {
            outcomes.push(failure.as_str());
        }
        if browser.wait_for_any(&outcomes, page.timeout)? != 0 {
            return Err(Error::LoginFlow(format!(
                "the provider refused the authenticator code (page shows {:?})",
                outcomes[1]
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl TotpSetupCeremony for CdpTotpSetup {
    async fn read_seed(&self) -> Result<Zeroizing<String>> {
        let this = self.clone();
        blocking(move || this.read()).await
    }

    async fn confirm(&self, code: &str) -> Result<()> {
        let this = self.clone();
        let code = Zeroizing::new(code.to_string());
        blocking(move || this.submit(&code)).await
    }
}

/// The Base32 secret of an `otpauth://totp/…` URI
/// ([Key Uri Format](https://github.com/google/google-authenticator/wiki/Key-Uri-Format)).
///
/// Only the profile Agent Harbor's TOTP generator implements is accepted
/// (SHA-1, 6 digits, 30 s, the defaults when the parameters are absent): a
/// seed sealed under the wrong profile would produce codes the provider
/// rejects at the next unattended sign-in.
pub fn seed_from_otpauth_uri(uri: &str) -> Result<Zeroizing<String>> {
    let parsed = url::Url::parse(uri).map_err(|_| browser_error("the key URI does not parse"))?;
    if parsed.scheme() != "otpauth" || parsed.host_str() != Some("totp") {
        return Err(browser_error("the key URI is not an otpauth://totp URI"));
    }
    let mut secret = None;
    for (name, value) in parsed.query_pairs() {
        let value = Zeroizing::new(value.into_owned());
        match name.as_ref() {
            "secret" => secret = Some(value),
            "algorithm" if !value.eq_ignore_ascii_case("SHA1") => {
                return Err(browser_error(format!(
                    "unsupported TOTP algorithm {}",
                    value.as_str()
                )));
            }
            "digits" if value.as_str() != "6" => {
                return Err(browser_error(format!(
                    "unsupported TOTP digits {}",
                    value.as_str()
                )));
            }
            "period" if value.as_str() != "30" => {
                return Err(browser_error(format!(
                    "unsupported TOTP period {}",
                    value.as_str()
                )));
            }
            _ => {}
        }
    }
    let secret = secret.ok_or_else(|| browser_error("the key URI has no secret"))?;
    normalize_setup_key(&secret)
}

/// A displayed setup key without its grouping spaces and padding, upper-case,
/// checked to be Base32.
pub fn normalize_setup_key(key: &str) -> Result<Zeroizing<String>> {
    let normalized: Zeroizing<String> = Zeroizing::new(
        key.chars()
            .filter(|c| !c.is_whitespace() && *c != '-' && *c != '=')
            .map(|c| c.to_ascii_uppercase())
            .collect(),
    );
    if normalized.is_empty() || data_encoding::BASE32_NOPAD.decode(normalized.as_bytes()).is_err() {
        return Err(browser_error("the setup key is not Base32"));
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otpauth_uri_yields_the_secret() {
        let seed = seed_from_otpauth_uri(
            "otpauth://totp/AH%20Mock:alice%40mail.example.test?secret=jbsw%20y3dp&issuer=AH%20Mock",
        )
        .expect("seed");
        assert_eq!(seed.as_str(), "JBSWY3DP");
    }

    #[test]
    fn otpauth_uri_with_another_profile_is_refused() {
        for uri in [
            "otpauth://totp/x?secret=JBSWY3DP&algorithm=SHA256",
            "otpauth://totp/x?secret=JBSWY3DP&digits=8",
            "otpauth://totp/x?secret=JBSWY3DP&period=60",
            "otpauth://hotp/x?secret=JBSWY3DP",
            "otpauth://totp/x?issuer=nobody",
        ] {
            assert!(seed_from_otpauth_uri(uri).is_err(), "{uri}");
        }
    }

    #[test]
    fn setup_key_is_normalized_and_checked() {
        assert_eq!(
            normalize_setup_key("jbsw y3dp ehpk 3pxp").unwrap().as_str(),
            "JBSWY3DPEHPK3PXP"
        );
        assert!(normalize_setup_key("not base32!").is_err());
        assert!(normalize_setup_key("   ").is_err());
    }

    #[test]
    fn headless_is_allowed_only_against_a_loopback_mock() {
        let mock = [
            "http://localhost:4100/account/security/passkey",
            "http://127.0.0.1:4100",
        ];
        assert!(check_window_policy(BrowserWindow::Headless, &mock).is_ok());
        for url in [
            "https://chatgpt.com/settings",
            "https://localhost.evil.example/",
            "http://127.0.0.1.nip.example/",
        ] {
            assert!(
                check_window_policy(BrowserWindow::Headless, &[mock[0], url]).is_err(),
                "{url}"
            );
            assert!(check_window_policy(BrowserWindow::Headed, &[url]).is_ok());
        }
    }

    #[test]
    fn headless_launch_adds_the_switch_and_keeps_the_pipe() {
        let launch = ChromiumLaunch::new("/bin/chromium", "/tmp/profile", BrowserWindow::Headless);
        let args = launch.args();
        assert!(args.contains(&"--remote-debugging-pipe".to_string()));
        assert!(args.contains(&"--headless=new".to_string()));
        assert!(args.contains(&"--password-store=basic".to_string()));
        // On macOS the enrollment browser reads its Safe Storage key from the
        // login Keychain like any Chromium, so it can read the cookies of a
        // profile a real Chromium signed in there. A mock keychain would
        // leave it signed out of such a profile; tests that must keep the
        // Keychain out add the switch through `extra_args`.
        assert!(!args.contains(&"--use-mock-keychain".to_string()));
        assert!(!args.iter().any(|a| a.starts_with("--remote-debugging-port")));
        let headed = ChromiumLaunch::new("/bin/chromium", "/tmp/profile", BrowserWindow::Headed);
        assert!(!headed.args().iter().any(|a| a.starts_with("--headless")));
    }
}
