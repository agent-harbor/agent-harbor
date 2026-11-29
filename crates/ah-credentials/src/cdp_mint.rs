// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CDP-attached consent mint (Credential-Automation M20, CM3; spec
//! `specs/Credential-Minting-and-Sync.md` § "CDP-Attached Consent Mint (CM3)").
//!
//! The account owner, present at their own machine, already has a signed-in
//! Chromium-family browser profile. This module starts that browser on the
//! profile's user-data directory, attaches to it over the
//! [Chrome DevTools Protocol](https://chromedevtools.github.io/devtools-protocol/)
//! and clicks through the provider's own CLI-token consent page for the user's
//! own account, so the user need not paste a token by hand. It never signs in,
//! never types into a page, and never asks the browser for cookies, storage or
//! passwords: the only protocol methods used are `Target.getTargets`,
//! `Target.createTarget`, `Target.attachToTarget`, `Page.bringToFront`,
//! `Page.navigate`, `Runtime.evaluate`, `Input.dispatchMouseEvent`,
//! `Target.closeTarget` and `Browser.close`.
//!
//! # Fail closed
//!
//! The consent page is read through a fixed contract of `data-testid` hooks
//! ([`ConsentHooks`]). Anything outside the contract (not signed in, a
//! different origin, an ambiguous or missing approve button, a refused grant, a
//! token of the wrong shape) stops the run with a [`CdpMintError`] whose
//! [`CdpMintError::user_message`] ends with the manual-paste fallback. Nothing
//! is guessed.
//!
//! # Secrets
//!
//! The token only ever lives in a [`SecretToken`]: `Debug` is redacted and the
//! memory is zeroed on drop. No error, log line or `Debug` output carries it,
//! and page text other than the token element is never returned.
//!
//! # Library use
//!
//! No process-wide state and no terminal access: the browser is spawned with
//! null standard streams and is always terminated, so a caller's terminal modes
//! cannot be changed by a run. Callers get errors, never exits.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;
use zeroize::Zeroize;

/// The fallback every consent-mint failure ends with.
pub const MANUAL_FALLBACK_HINT: &str = "Manual fallback: run `ah credentials mint --provider claude` \
     (it wraps `claude setup-token`), or paste an already-minted token with \
     `ah credentials mint --provider claude --token-stdin`.";

/// Why a CDP consent mint stopped.
#[derive(Debug, thiserror::Error)]
pub enum CdpMintError {
    /// The browser could not be started, exited early, or never opened its
    /// DevTools endpoint.
    #[error("browser: {0}")]
    Browser(String),
    /// The DevTools connection failed or answered with a protocol error.
    #[error("DevTools protocol: {0}")]
    Protocol(String),
    /// The profile is not signed in to the provider (or the page left the
    /// consent origin, which is what a redirect to a login looks like).
    #[error("the browser profile is not signed in to the provider: {0}")]
    NotSignedIn(String),
    /// The consent page is not in the state the contract expects.
    #[error("the consent page is not in the expected state: {0}")]
    UnexpectedPage(String),
    /// The provider refused the grant after the approve click.
    #[error("the provider refused the CLI-token grant")]
    ConsentRefused,
    /// The approve click did not lead to an issued token in time.
    #[error("no token was issued after approving the consent")]
    NoTokenIssued,
    /// The page showed a token that does not have the provider's token shape.
    #[error("the page showed a token with an unexpected shape")]
    MalformedToken,
    /// The 1-token inference probe did not confirm a working token.
    #[error("the token probe did not confirm a working token: {0}")]
    ProbeFailed(String),
}

impl CdpMintError {
    /// The error followed by [`MANUAL_FALLBACK_HINT`], for showing to a user.
    pub fn user_message(&self) -> String {
        format!("{self}. {MANUAL_FALLBACK_HINT}")
    }
}

/// An issued token: redacted `Debug`, zeroed on drop.
pub struct SecretToken(String);

impl SecretToken {
    /// Wrap a token. Shape validation is the caller's ([`validate_claude_token`]).
    pub fn new(token: String) -> Self {
        Self(token)
    }

    /// The token text. Callers must not log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretToken(<redacted>)")
    }
}

impl Drop for SecretToken {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Whether `token` has the shape of a Claude setup-token: `sk-ant-` followed by
/// at least 13 characters of `[A-Za-z0-9_-]`.
pub fn validate_claude_token(token: &str) -> bool {
    token.len() >= 20
        && token.starts_with("sk-ant-")
        && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The `data-testid` hooks of the consent-page contract.
#[derive(Debug, Clone, Copy)]
pub struct ConsentHooks {
    /// Present when the provider asks the user to sign in.
    pub login_required: &'static str,
    /// Present when the page shows a signed-in account.
    pub account: &'static str,
    /// The one approve button.
    pub approve: &'static str,
    /// Present when the provider refused the grant.
    pub error: &'static str,
    /// The element whose text is the issued token.
    pub token: &'static str,
}

impl ConsentHooks {
    /// The contract served by the mock provider and documented in the spec.
    pub const CONTRACT: ConsentHooks = ConsentHooks {
        login_required: "consent-login-required",
        account: "consent-account",
        approve: "consent-approve",
        error: "consent-error",
        token: "issued-token",
    };
}

/// How to start the browser on a profile.
#[derive(Debug, Clone)]
pub struct BrowserLaunch {
    /// The Chromium-family executable.
    pub executable: PathBuf,
    /// The user-data directory (the signed-in profile).
    pub user_data_dir: PathBuf,
    /// Run without a window. Off by default so a provider step-up can be
    /// completed by the user.
    pub headless: bool,
    /// Extra command-line flags (diagnostics, sandbox settings in containers).
    pub extra_args: Vec<String>,
    /// How long to wait for the DevTools endpoint.
    pub startup_timeout: Duration,
    /// Speak DevTools over a pipe pair (`--remote-debugging-pipe`, file
    /// descriptors 3 and 4) instead of a loopback TCP port. On by default on
    /// Unix: a TCP DevTools port accepts any local process, of any user, that
    /// finds it, and the browser holds a signed-in provider session. The
    /// interactive `ah credentials login` turns it off (its operator attaches
    /// to the window's port in tests); Windows always uses the port.
    pub devtools_pipe: bool,
}

impl BrowserLaunch {
    /// A launch of `executable` on `user_data_dir` with default timeouts.
    pub fn new(executable: PathBuf, user_data_dir: PathBuf) -> Self {
        Self {
            executable,
            user_data_dir,
            headless: false,
            extra_args: Vec::new(),
            startup_timeout: Duration::from_secs(30),
            devtools_pipe: cfg!(unix),
        }
    }

    /// Whether this launch uses the DevTools pipe.
    fn uses_pipe(&self) -> bool {
        cfg!(unix) && self.devtools_pipe
    }

    /// The browser's command line, before the start page.
    ///
    /// No `--use-mock-keychain`. On macOS a Chromium keeps the key that
    /// encrypts its cookies ("Chromium Safe Storage") in the login Keychain
    /// unless that switch replaces it with a fixed mock key
    /// (<https://source.chromium.org/chromium/chromium/src/+/main:components/os_crypt/sync/keychain_password_mac.mm>).
    /// This browser opens the user's own profile in place, never a copy of it:
    /// the managed Agent Browser Profile the enrollment browser
    /// (`cdp_enrollment::ChromiumLaunch`) and `ah credentials login` also sign
    /// in, or a `--profile-dir` a Chromium of the user's signed in. With a mock
    /// key it could not decrypt the cookies those browsers wrote, so a
    /// signed-in profile would look signed out, and the cookies it wrote would
    /// in turn be unreadable to them. Tests that must keep a macOS Chromium
    /// off the login Keychain pass the switch through `extra_args`
    /// (`AH_MINT_BROWSER_ARGS`, `specs/CLI/credentials.md`).
    pub(crate) fn args(&self) -> Vec<String> {
        let devtools = if self.uses_pipe() {
            // No listening socket at all: only this process holds the pipes.
            "--remote-debugging-pipe".to_string()
        } else {
            // Port 0: Chromium picks a free port and binds it on loopback
            // only (`--remote-debugging-address` is deliberately never
            // passed).
            "--remote-debugging-port=0".to_string()
        };
        let mut args = vec![
            devtools,
            format!("--user-data-dir={}", self.user_data_dir.display()),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            // Linux: never prompt a keyring from here. The managed profile's
            // imported cookies are stored without OS-keystore encryption.
            // (The switch selects a Linux backend only; see above for macOS.)
            "--password-store=basic".to_string(),
            // Hermeticity: this browser is only here to drive one provider
            // flow, so it must not sync, update components or phone home
            // meanwhile.
            "--disable-background-networking".to_string(),
            "--disable-sync".to_string(),
            "--disable-component-update".to_string(),
            "--disable-default-apps".to_string(),
            "--no-pings".to_string(),
        ];
        if self.headless {
            args.push("--headless=new".to_string());
        }
        args.extend(self.extra_args.iter().cloned());
        args
    }
}

/// What to drive and how long to wait.
#[derive(Debug, Clone)]
pub struct ConsentRequest {
    /// The consent page.
    pub consent_url: Url,
    /// The contract hooks.
    pub hooks: ConsentHooks,
    /// How long the page may take to reach a recognised state.
    pub page_timeout: Duration,
    /// How long the token may take to appear after the click.
    pub token_timeout: Duration,
}

impl ConsentRequest {
    /// A request for `consent_url` with the contract hooks and default timeouts.
    pub fn new(consent_url: Url) -> Self {
        Self {
            consent_url,
            hooks: ConsentHooks::CONTRACT,
            page_timeout: Duration::from_secs(30),
            token_timeout: Duration::from_secs(30),
        }
    }
}

/// Parse the `DevToolsActivePort` file Chromium writes in its user-data
/// directory: line 1 is the port, line 2 the browser endpoint path.
pub fn parse_devtools_active_port(contents: &str) -> Option<(u16, String)> {
    let mut lines = contents.lines();
    let port: u16 = lines.next()?.trim().parse().ok().filter(|p| *p != 0)?;
    let path = lines.next()?.trim();
    path.starts_with('/').then(|| (port, path.to_string()))
}

/// The environment variables of this process that carry a secret and so are
/// withheld from the browser child: every `AH_*` variable whose name says it
/// holds a password, passphrase, token or secret (`AH_LOGIN_PASSWORD`,
/// `AH_VAULT_PASSPHRASE`, ...).
pub(crate) fn secret_environment_names() -> Vec<std::ffi::OsString> {
    secret_names_among(std::env::vars_os().map(|(name, _)| name))
}

fn secret_names_among(names: impl Iterator<Item = std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    names
        .filter(|name| {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            upper.starts_with("AH_")
                && ["PASSWORD", "PASSPHRASE", "TOKEN", "SECRET"]
                    .iter()
                    .any(|word| upper.contains(word))
        })
        .collect()
}

/// Where a launched browser speaks DevTools.
enum Endpoint {
    /// The loopback WebSocket of `--remote-debugging-port`.
    WebSocket(String),
    /// The pipe pair of `--remote-debugging-pipe`, until a client takes it
    /// (a pipe has exactly one client).
    #[cfg(unix)]
    Pipe(std::sync::Mutex<Option<PipePair>>),
}

/// This side of the DevTools pipes: commands go to the browser's fd 3,
/// answers come from its fd 4. Messages are NUL-terminated JSON.
#[cfg(unix)]
struct PipePair {
    to_browser: tokio::net::unix::pipe::Sender,
    from_browser: tokio::io::BufReader<tokio::net::unix::pipe::Receiver>,
}

/// A running browser with its DevTools endpoint. Dropping it kills the process.
pub(crate) struct LaunchedBrowser {
    child: Child,
    endpoint: Endpoint,
}

/// The two pipes of `--remote-debugging-pipe`.
#[cfg(unix)]
struct DevtoolsPipes {
    /// This process writes commands here.
    to_browser: std::os::fd::OwnedFd,
    /// This process reads answers here.
    from_browser: std::os::fd::OwnedFd,
    /// The child's ends (its fd 3 and 4 after the spawn); dropped right after
    /// it, so a dead browser reads as end of file rather than a hang.
    child_ends: [std::os::fd::OwnedFd; 2],
}

/// Two close-on-exec pipes for `--remote-debugging-pipe`, and the `pre_exec`
/// hook that gives the child the read end of the first as fd 3 and the write
/// end of the second as fd 4 (as `cdp_enrollment::CdpBrowser` does).
#[cfg(unix)]
fn devtools_pipes(command: &mut Command) -> Result<DevtoolsPipes, CdpMintError> {
    use std::os::fd::{AsRawFd as _, OwnedFd};
    let error =
        |e: std::io::Error| CdpMintError::Browser(format!("cannot create the DevTools pipes: {e}"));
    // Both pipes are close-on-exec: only the copies `pre_exec` places on fds
    // 3 and 4 reach the browser.
    let (child_commands, commands) = std::io::pipe().map_err(error)?;
    let (answers, child_answers) = std::io::pipe().map_err(error)?;
    let (child_read, child_write) = (child_commands.as_raw_fd(), child_answers.as_raw_fd());
    // SAFETY: the closure runs in the forked child before exec and only calls
    // the async-signal-safe `fcntl` and `dup2`. It first moves both
    // descriptors above 9 (close-on-exec copies), so placing one on fd 3 can
    // never clobber the other when it already is fd 3 or 4.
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
    Ok(DevtoolsPipes {
        to_browser: OwnedFd::from(commands),
        from_browser: OwnedFd::from(answers),
        child_ends: [OwnedFd::from(child_commands), OwnedFd::from(child_answers)],
    })
}

impl LaunchedBrowser {
    pub(crate) async fn launch(options: &BrowserLaunch) -> Result<Self, CdpMintError> {
        #[cfg(unix)]
        if options.uses_pipe() {
            return Self::launch_with_pipe(options).await;
        }
        Self::launch_with_port(options).await
    }

    /// The command line and environment every launch shares.
    fn command(options: &BrowserLaunch) -> Command {
        let mut command = Command::new(&options.executable);
        // The browser runs pages from a third party; none of the secrets the
        // caller was handed through its environment (a login password, the
        // vault passphrase) may be inherited by it.
        for name in secret_environment_names() {
            command.env_remove(name);
        }
        command
            .args(options.args())
            .arg("about:blank")
            // The browser must not share the caller's terminal: null streams
            // mean it can neither read keys nor change terminal modes.
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    #[cfg(unix)]
    async fn launch_with_pipe(options: &BrowserLaunch) -> Result<Self, CdpMintError> {
        let mut command = Self::command(options);
        let pipes = devtools_pipes(&mut command)?;
        let spawned = command.spawn();
        // The browser's own ends were duplicated into it: close them here.
        drop(pipes.child_ends);
        let (to_browser, from_browser) = (pipes.to_browser, pipes.from_browser);
        let child = spawned.map_err(|e| {
            CdpMintError::Browser(format!(
                "cannot start {}: {e}",
                options.executable.display()
            ))
        })?;
        let error = |e: std::io::Error| {
            CdpMintError::Browser(format!("cannot open the DevTools pipes: {e}"))
        };
        let to_browser =
            tokio::net::unix::pipe::Sender::from_owned_fd(to_browser).map_err(error)?;
        let from_browser =
            tokio::net::unix::pipe::Receiver::from_owned_fd(from_browser).map_err(error)?;
        Ok(Self {
            child,
            endpoint: Endpoint::Pipe(std::sync::Mutex::new(Some(PipePair {
                to_browser,
                from_browser: tokio::io::BufReader::new(from_browser),
            }))),
        })
    }

    /// A DevTools client of this browser. Over the pipe there is one.
    pub(crate) async fn devtools(&self) -> Result<Cdp, CdpMintError> {
        match &self.endpoint {
            Endpoint::WebSocket(url) => Cdp::connect(url).await,
            #[cfg(unix)]
            Endpoint::Pipe(pair) => {
                let pair = pair
                    .lock()
                    .map_err(|_| CdpMintError::Protocol("the DevTools pipe is poisoned".into()))?
                    .take()
                    .ok_or_else(|| {
                        CdpMintError::Protocol("the DevTools pipe already has its client".into())
                    })?;
                Ok(Cdp {
                    socket: Transport::Pipe(Box::new(pair)),
                    next_id: 0,
                })
            }
        }
    }

    async fn launch_with_port(options: &BrowserLaunch) -> Result<Self, CdpMintError> {
        let port_file = options.user_data_dir.join("DevToolsActivePort");
        // A stale file from an earlier run would point at a dead port.
        match std::fs::remove_file(&port_file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(CdpMintError::Browser(format!(
                    "cannot clear {}: {e}",
                    port_file.display()
                )));
            }
        }
        let mut command = Self::command(options);
        let mut child = command.spawn().map_err(|e| {
            CdpMintError::Browser(format!(
                "cannot start {}: {e}",
                options.executable.display()
            ))
        })?;

        let deadline = Instant::now() + options.startup_timeout;
        loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| CdpMintError::Browser(format!("cannot poll the browser: {e}")))?
            {
                return Err(CdpMintError::Browser(format!(
                    "the browser exited during startup ({status}); is another browser already \
                     using this profile?"
                )));
            }
            if let Ok(contents) = std::fs::read_to_string(&port_file) {
                if let Some((port, path)) = parse_devtools_active_port(&contents) {
                    return Ok(Self {
                        child,
                        endpoint: Endpoint::WebSocket(format!("ws://127.0.0.1:{port}{path}")),
                    });
                }
            }
            if Instant::now() >= deadline {
                let _ = child.start_kill();
                // Reap it now rather than leaving a zombie until the drop.
                let _ = child.wait().await;
                return Err(CdpMintError::Browser(
                    "the browser did not open its DevTools endpoint in time".to_string(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// End the browser: ask politely, then kill.
    pub(crate) async fn terminate(mut self) {
        if tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await.is_err() {
            let _ = self.child.start_kill();
            let _ = self.child.wait().await;
        }
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How a [`Cdp`] client reaches the browser.
enum Transport {
    WebSocket(Box<Socket>),
    #[cfg(unix)]
    Pipe(Box<PipePair>),
}

/// The longest DevTools message read from the pipe (a page's evaluated JSON
/// stays far below it).
#[cfg(unix)]
const MAX_PIPE_MESSAGE_BYTES: u64 = 64 * 1024 * 1024;

impl Transport {
    async fn send(&mut self, text: String) -> Result<(), String> {
        match self {
            Self::WebSocket(socket) => {
                socket.send(Message::text(text)).await.map_err(|e| e.to_string())
            }
            #[cfg(unix)]
            Self::Pipe(pair) => {
                use tokio::io::AsyncWriteExt as _;
                let mut bytes = text.into_bytes();
                bytes.push(0);
                pair.to_browser.write_all(&bytes).await.map_err(|e| e.to_string())
            }
        }
    }

    /// The next text message; `None` once the browser closed the channel.
    async fn next_text(&mut self) -> Option<Result<String, String>> {
        match self {
            Self::WebSocket(socket) => loop {
                match socket.next().await? {
                    Ok(Message::Text(text)) => return Some(Ok(text.as_str().to_string())),
                    Ok(_) => continue,
                    Err(e) => return Some(Err(e.to_string())),
                }
            },
            #[cfg(unix)]
            Self::Pipe(pair) => {
                use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};
                let mut bytes = Vec::new();
                let mut limited = (&mut pair.from_browser).take(MAX_PIPE_MESSAGE_BYTES);
                match limited.read_until(0, &mut bytes).await {
                    Ok(0) => None,
                    Ok(_) if bytes.last() != Some(&0) => {
                        Some(Err("a DevTools message was cut off or too long".into()))
                    }
                    Ok(_) => {
                        bytes.pop();
                        Some(
                            String::from_utf8(bytes)
                                .map_err(|_| "a DevTools message is not UTF-8".into()),
                        )
                    }
                    Err(e) => Some(Err(e.to_string())),
                }
            }
        }
    }
}

/// A minimal CDP client: request/response only, events are skipped.
pub(crate) struct Cdp {
    socket: Transport,
    next_id: u64,
}

const CALL_TIMEOUT: Duration = Duration::from_secs(20);

impl Cdp {
    pub(crate) async fn connect(ws_url: &str) -> Result<Self, CdpMintError> {
        let (socket, _) =
            tokio::time::timeout(CALL_TIMEOUT, tokio_tungstenite::connect_async(ws_url))
                .await
                .map_err(|_| {
                    CdpMintError::Protocol("connecting to the DevTools endpoint timed out".into())
                })?
                .map_err(|e| CdpMintError::Protocol(format!("cannot connect to DevTools: {e}")))?;
        Ok(Self {
            socket: Transport::WebSocket(Box::new(socket)),
            next_id: 0,
        })
    }

    /// Send one command and wait for its response, skipping events and other
    /// responses.
    pub(crate) async fn call(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, CdpMintError> {
        self.next_id += 1;
        let id = self.next_id;
        let mut request = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session_id {
            request["sessionId"] = json!(session);
        }
        self.socket
            .send(request.to_string())
            .await
            .map_err(|e| CdpMintError::Protocol(format!("sending {method}: {e}")))?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let text = tokio::time::timeout(remaining, self.socket.next_text())
                .await
                .map_err(|_| CdpMintError::Protocol(format!("{method} timed out")))?
                .ok_or_else(|| CdpMintError::Protocol("the DevTools connection closed".into()))?
                .map_err(|e| CdpMintError::Protocol(format!("reading {method}: {e}")))?;
            let Ok(message) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                // The message is protocol text, not page content.
                let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                let text = error.get("message").and_then(Value::as_str).unwrap_or("error");
                return Err(CdpMintError::Protocol(format!(
                    "{method} failed ({code}): {text}"
                )));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Evaluate `expression` in the attached page and return its JSON value.
    pub(crate) async fn evaluate(
        &mut self,
        session: &str,
        expression: &str,
    ) -> Result<Value, CdpMintError> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true }),
                Some(session),
            )
            .await?;
        if result.get("exceptionDetails").is_some() {
            return Err(CdpMintError::Protocol(
                "the page script raised an exception".into(),
            ));
        }
        Ok(result["result"].get("value").cloned().unwrap_or(Value::Null))
    }
}

/// One read-only look at the consent page, as the contract sees it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct PageState {
    /// `location.origin`.
    pub origin: String,
    /// `document.readyState == "complete"`.
    pub complete: bool,
    /// Number of login-required elements.
    pub login: u32,
    /// Number of signed-in-account elements.
    pub account: u32,
    /// Number of approve buttons.
    pub approve: u32,
    /// Number of refusal elements.
    pub error: u32,
    /// Texts of the token elements (only collected after the click).
    pub tokens: Vec<String>,
    /// Number of token elements.
    pub token_count: u32,
}

/// `Debug` shows the token elements only as a count: `tokens` holds the issued
/// token once the grant is approved, and a state must never print it (for
/// example in an `assert_eq!` failure or a log line).
impl std::fmt::Debug for PageState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageState")
            .field("origin", &self.origin)
            .field("complete", &self.complete)
            .field("login", &self.login)
            .field("account", &self.account)
            .field("approve", &self.approve)
            .field("error", &self.error)
            .field("token_count", &self.token_count)
            .field("tokens", &format_args!("<{} redacted>", self.tokens.len()))
            .finish()
    }
}

/// What the pre-click page state means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreClick {
    /// Keep polling: the page is not yet in a recognised state.
    Wait,
    /// Signed in, exactly one approve button: safe to click.
    Ready,
    /// Stop with this error.
    Stop(StopReason),
}

/// Why the driver stops before clicking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// Not signed in.
    NotSignedIn(String),
    /// Not the expected page.
    Unexpected(String),
}

/// Classify a pre-click [`PageState`] against the consent origin (pure, so the
/// fail-closed table is unit-tested without a browser).
pub fn classify_before_click(state: &PageState, consent_origin: &str) -> PreClick {
    if !state.complete {
        return PreClick::Wait;
    }
    if state.origin != consent_origin {
        // A redirect to another origin is what a provider's login redirect
        // looks like. Only the origin is reported, never the path or query.
        return PreClick::Stop(StopReason::NotSignedIn(format!(
            "the page moved to {} instead of {consent_origin}",
            state.origin
        )));
    }
    if state.login > 0 {
        return PreClick::Stop(StopReason::NotSignedIn(
            "the consent page asks to sign in".to_string(),
        ));
    }
    if state.token_count > 0 {
        return PreClick::Stop(StopReason::Unexpected(
            "a token is already shown before any approval".to_string(),
        ));
    }
    if state.approve > 1 {
        return PreClick::Stop(StopReason::Unexpected(format!(
            "{} approve buttons were found, expected exactly one",
            state.approve
        )));
    }
    if state.approve == 1 && state.account >= 1 {
        return PreClick::Ready;
    }
    // Complete but unrecognised: it may still be rendering client-side, so the
    // caller keeps polling until its timeout and then reports `Unexpected`.
    PreClick::Wait
}

/// The page-state script. Hook ids are embedded as JSON string literals, so a
/// hook value can never alter the script.
fn state_script(hooks: &ConsentHooks, include_tokens: bool) -> String {
    let lit = |s: &str| serde_json::to_string(s).expect("string serializes");
    format!(
        "(() => {{ const q = (id) => Array.from(document.querySelectorAll('[data-testid=' + \
         JSON.stringify(id) + ']')); \
         const tokens = q({token}); \
         return {{ origin: location.origin, complete: document.readyState === 'complete', \
         login: q({login}).length, account: q({account}).length, approve: q({approve}).length, \
         error: q({error}).length, tokenCount: tokens.length, \
         tokens: {include_tokens} ? tokens.map(e => (e.textContent || '').trim()) : [] }}; }})()",
        token = lit(hooks.token),
        login = lit(hooks.login_required),
        account = lit(hooks.account),
        approve = lit(hooks.approve),
        error = lit(hooks.error),
    )
}

fn parse_state(value: &Value) -> Option<PageState> {
    let count = |key: &str| value.get(key).and_then(Value::as_u64).map(|n| n as u32);
    Some(PageState {
        origin: value.get("origin")?.as_str()?.to_string(),
        complete: value.get("complete")?.as_bool()?,
        login: count("login")?,
        account: count("account")?,
        approve: count("approve")?,
        error: count("error")?,
        token_count: count("tokenCount")?,
        tokens: value
            .get("tokens")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
    })
}

/// Read the page state. A transient failure (the execution context vanishing
/// while the page navigates) yields `None`; the caller polls again.
async fn read_state(
    cdp: &mut Cdp,
    session: &str,
    hooks: &ConsentHooks,
    include_tokens: bool,
) -> Option<PageState> {
    let value = cdp.evaluate(session, &state_script(hooks, include_tokens)).await.ok()?;
    parse_state(&value)
}

/// Mint a token by driving the consent page in the profile `launch` names.
///
/// The browser is started, driven and terminated within this call, whatever the
/// outcome.
pub async fn mint_via_cdp(
    launch: &BrowserLaunch,
    request: &ConsentRequest,
) -> Result<SecretToken, CdpMintError> {
    let browser = LaunchedBrowser::launch(launch).await?;
    let outcome = drive(&browser, request).await;
    browser.terminate().await;
    outcome
}

/// Attach to the tab the browser opened itself when it has one, so no second tab
/// is left behind; create one only if the browser started without a page.
/// Returns the target id and the flattened session id.
pub(crate) async fn attach_first_page(cdp: &mut Cdp) -> Result<(String, String), CdpMintError> {
    let existing = cdp.call("Target.getTargets", json!({}), None).await?;
    let first_page = existing["targetInfos"]
        .as_array()
        .and_then(|infos| infos.iter().find(|i| i["type"] == "page" && i["url"] == "about:blank"));
    let target_id = match first_page.and_then(|i| i["targetId"].as_str()) {
        Some(id) => id.to_string(),
        None => {
            let target =
                cdp.call("Target.createTarget", json!({ "url": "about:blank" }), None).await?;
            target["targetId"]
                .as_str()
                .ok_or_else(|| {
                    CdpMintError::Protocol("Target.createTarget returned no targetId".into())
                })?
                .to_string()
        }
    };
    let attached = cdp
        .call(
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            None,
        )
        .await?;
    let session = attached["sessionId"]
        .as_str()
        .ok_or_else(|| {
            CdpMintError::Protocol("Target.attachToTarget returned no sessionId".into())
        })?
        .to_string();
    Ok((target_id, session))
}

async fn drive(
    browser: &LaunchedBrowser,
    request: &ConsentRequest,
) -> Result<SecretToken, CdpMintError> {
    let mut cdp = browser.devtools().await?;
    let (target_id, session) = attach_first_page(&mut cdp).await?;

    let result = drive_page(&mut cdp, &session, request).await;

    // Best effort: close the tab and the browser; the caller kills the process
    // if it lingers.
    let _ = cdp.call("Target.closeTarget", json!({ "targetId": target_id }), None).await;
    let _ = cdp.call("Browser.close", json!({}), None).await;
    result
}

async fn drive_page(
    cdp: &mut Cdp,
    session: &str,
    request: &ConsentRequest,
) -> Result<SecretToken, CdpMintError> {
    let consent_origin = request.consent_url.origin().ascii_serialization();

    let navigated = cdp
        .call(
            "Page.navigate",
            json!({ "url": request.consent_url.as_str() }),
            Some(session),
        )
        .await?;
    if navigated.get("errorText").is_some() {
        // The reason text can name the URL; report only that navigation failed.
        return Err(CdpMintError::UnexpectedPage(
            "the browser could not load the consent page".to_string(),
        ));
    }

    // Wait for a recognised pre-click state.
    let deadline = Instant::now() + request.page_timeout;
    let mut last: Option<PageState> = None;
    loop {
        if let Some(state) = read_state(cdp, session, &request.hooks, false).await {
            match classify_before_click(&state, &consent_origin) {
                PreClick::Ready => break,
                PreClick::Stop(StopReason::NotSignedIn(why)) => {
                    return Err(CdpMintError::NotSignedIn(why));
                }
                PreClick::Stop(StopReason::Unexpected(why)) => {
                    return Err(CdpMintError::UnexpectedPage(why));
                }
                PreClick::Wait => last = Some(state),
            }
        }
        if Instant::now() >= deadline {
            let detail = match last {
                Some(s) if s.complete => format!(
                    "none of the expected sign-in, account or approve elements appeared \
                     (approve buttons: {}, account elements: {})",
                    s.approve, s.account
                ),
                _ => "the page did not finish loading".to_string(),
            };
            return Err(CdpMintError::UnexpectedPage(detail));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    click_approve(cdp, session, &request.hooks).await?;

    // Wait for the issued token (or a refusal).
    let deadline = Instant::now() + request.token_timeout;
    loop {
        if let Some(state) = read_state(cdp, session, &request.hooks, true).await {
            if state.origin == consent_origin {
                if state.error > 0 {
                    return Err(CdpMintError::ConsentRefused);
                }
                if state.token_count > 1 {
                    return Err(CdpMintError::UnexpectedPage(
                        "more than one token element was shown".to_string(),
                    ));
                }
                if let Some(text) = state.tokens.into_iter().next() {
                    return if validate_claude_token(&text) {
                        Ok(SecretToken::new(text))
                    } else {
                        Err(CdpMintError::MalformedToken)
                    };
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(CdpMintError::NoTokenIssued);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Click the approve button's centre with real mouse events, so the page sees
/// a trusted (`isTrusted`) click.
async fn click_approve(
    cdp: &mut Cdp,
    session: &str,
    hooks: &ConsentHooks,
) -> Result<(), CdpMintError> {
    let selector = format!(
        "[data-testid={}]",
        serde_json::to_string(hooks.approve).expect("string serializes")
    );
    click_selector(cdp, session, &selector, "the approve button").await
}

/// Click the centre of the first element matching the CSS `selector` with real
/// mouse events (`isTrusted` clicks). `what` names the element in the error
/// when it is missing, invisible or disabled; the selector is never reported.
pub(crate) async fn click_selector(
    cdp: &mut Cdp,
    session: &str,
    selector: &str,
    what: &str,
) -> Result<(), CdpMintError> {
    let finder = format!(
        "document.querySelector({})",
        serde_json::to_string(selector).expect("string serializes")
    );
    click_found(cdp, session, &finder, what).await
}

/// Click the centre of the element the read-only JavaScript expression
/// `finder` evaluates to (`null` when there is none) with real mouse events
/// (`isTrusted` clicks). `what` names the element in the error when it is
/// missing, invisible or disabled; the expression is never reported.
pub(crate) async fn click_found(
    cdp: &mut Cdp,
    session: &str,
    finder: &str,
    what: &str,
) -> Result<(), CdpMintError> {
    let script = format!(
        "(() => {{ const e = ({finder}); if (!e) return null; \
         e.scrollIntoView({{ block: 'center', inline: 'center' }}); \
         const r = e.getBoundingClientRect(); \
         if (r.width <= 0 || r.height <= 0 || e.disabled) return null; \
         return {{ x: r.left + r.width / 2, y: r.top + r.height / 2 }}; }})()"
    );
    // Mouse input only reaches a page the browser treats as the active one.
    cdp.call("Page.bringToFront", json!({}), Some(session)).await?;
    let point = cdp.evaluate(session, &script).await?;
    let (Some(x), Some(y)) = (
        point.get("x").and_then(Value::as_f64),
        point.get("y").and_then(Value::as_f64),
    ) else {
        return Err(CdpMintError::UnexpectedPage(format!(
            "{what} is not visible or not enabled"
        )));
    };
    for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
        let mut params = json!({ "type": kind, "x": x, "y": y, "buttons": buttons });
        if kind != "mouseMoved" {
            params["button"] = json!("left");
            params["clickCount"] = json!(1);
        }
        cdp.call("Input.dispatchMouseEvent", params, Some(session)).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Uniqueness probe
// ---------------------------------------------------------------------------

/// A short, non-reversible fingerprint of an organization identifier: the first
/// 12 hex characters of its SHA-256. Reports show this, never the identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrgFingerprint(String);

impl OrgFingerprint {
    /// Fingerprint an organization identifier.
    pub fn of(organization_id: &str) -> Self {
        let digest = Sha256::digest(organization_id.trim().as_bytes());
        Self(digest.iter().take(6).map(|b| format!("{b:02x}")).collect())
    }

    /// The 12 hex characters.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for OrgFingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The default probe base: the provider's inference API.
pub const DEFAULT_PROBE_BASE_URL: &str = "https://api.anthropic.com";

/// Whether the token may be sent to `base`: `https`, or `http` on loopback.
pub(crate) fn probe_target_allowed(base: &Url) -> bool {
    match base.scheme() {
        "https" => true,
        "http" => match base.host() {
            Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

/// Send the 1-token inference probe with `token` and return the fingerprint of
/// the organization the response names (`anthropic-organization-id`).
///
/// A `setup-token` carries only the `user:inference` scope, so the profile
/// endpoint rejects it; a real one-token inference request is the liveness
/// check, and its organization header is what tells two accounts apart.
pub async fn probe_organization(
    base: &Url,
    token: &SecretToken,
) -> Result<OrgFingerprint, CdpMintError> {
    if !probe_target_allowed(base) {
        return Err(CdpMintError::ProbeFailed(
            "refusing to send the token to a probe URL that is neither https nor loopback http"
                .to_string(),
        ));
    }
    let client = reqwest::Client::builder()
        // A redirect could carry the token's Authorization header elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| CdpMintError::ProbeFailed(format!("cannot build the HTTP client: {e}")))?;
    let url = format!("{}/v1/messages", base.as_str().trim_end_matches('/'));
    let response = client
        .post(url)
        .bearer_auth(token.expose())
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "oauth-2025-04-20")
        .json(&json!({
            "model": ah_domain_types::model_defaults::ANTHROPIC_PROBE,
            "max_tokens": 1,
            "messages": [{ "role": "user", "content": "ping" }],
        }))
        .send()
        .await
        .map_err(|e| {
            CdpMintError::ProbeFailed(format!("the request failed: {}", e.without_url()))
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(CdpMintError::ProbeFailed(format!(
            "the API answered HTTP {}",
            status.as_u16()
        )));
    }
    let organization = response
        .headers()
        .get("anthropic-organization-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            CdpMintError::ProbeFailed("the response named no organization".to_string())
        })?;
    Ok(OrgFingerprint::of(organization))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "http://claude.example.test:8080";

    #[test]
    fn production_launch_keeps_the_os_keychain_and_appends_the_extra_switches() {
        let mut launch = BrowserLaunch::new(
            PathBuf::from("/bin/chromium"),
            PathBuf::from("/tmp/profile"),
        );
        let args = launch.args();
        // Review finding 1 of PR 713: on Unix no DevTools TCP port at all,
        // which any local process of any user could attach to.
        #[cfg(unix)]
        {
            assert!(args.contains(&"--remote-debugging-pipe".to_string()));
            assert!(!args.iter().any(|a| a.starts_with("--remote-debugging-port")));
            let mut port = launch.clone();
            port.devtools_pipe = false;
            assert!(port.args().contains(&"--remote-debugging-port=0".to_string()));
        }
        #[cfg(not(unix))]
        assert!(args.contains(&"--remote-debugging-port=0".to_string()));
        assert!(args.contains(&"--user-data-dir=/tmp/profile".to_string()));
        assert!(args.contains(&"--password-store=basic".to_string()));
        // The profile is opened in place, so it must read the cookies the
        // enrollment and login browsers wrote with the login Keychain's key
        // on macOS: no mock keychain in production.
        assert!(!args.contains(&"--use-mock-keychain".to_string()));
        assert!(!args.iter().any(|a| a.starts_with("--headless")));

        launch.headless = true;
        launch.extra_args = vec![
            "--use-mock-keychain".to_string(),
            "--no-sandbox".to_string(),
        ];
        let args = launch.args();
        assert!(args.contains(&"--headless=new".to_string()));
        assert_eq!(
            args[args.len() - 2..],
            [
                "--use-mock-keychain".to_string(),
                "--no-sandbox".to_string()
            ],
            "a test's switches come from `extra_args`, last, so they can override"
        );
    }

    #[test]
    fn secret_environment_is_withheld_from_the_browser_and_the_rest_is_kept() {
        let names = [
            "AH_LOGIN_PASSWORD",
            "AH_VAULT_PASSPHRASE",
            "ah_some_token",
            "AH_CLIENT_SECRET",
            "AH_MINT_BROWSER_ARGS",
            "AH_HOME",
            "PATH",
            "DISPLAY",
            "OTHER_PASSWORD",
        ]
        .map(std::ffi::OsString::from);
        let withheld: Vec<String> = secret_names_among(names.into_iter())
            .into_iter()
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            withheld,
            [
                "AH_LOGIN_PASSWORD",
                "AH_VAULT_PASSPHRASE",
                "ah_some_token",
                "AH_CLIENT_SECRET"
            ]
        );
    }

    fn ready() -> PageState {
        PageState {
            origin: ORIGIN.to_string(),
            complete: true,
            account: 1,
            approve: 1,
            ..PageState::default()
        }
    }

    #[test]
    fn token_shape_is_checked() {
        assert!(validate_claude_token("sk-ant-oat01-abcdefghijklmnop"));
        assert!(!validate_claude_token("sk-ant-short"));
        assert!(!validate_claude_token("not-a-token-at-all-but-long-enough"));
        assert!(!validate_claude_token("sk-ant-oat01-abc def ghijklmnop"));
        assert!(!validate_claude_token(
            "sk-ant-oat01-<script>alert(1)</script>"
        ));
    }

    #[test]
    fn secret_token_debug_is_redacted() {
        let token = SecretToken::new("sk-ant-oat01-supersecretvalue".to_string());
        let shown = format!("{token:?}");
        assert!(!shown.contains("supersecret"), "{shown}");
        assert_eq!(token.expose(), "sk-ant-oat01-supersecretvalue");
    }

    #[test]
    fn page_state_debug_never_shows_the_token_text() {
        let mut state = ready();
        state.token_count = 1;
        state.tokens = vec!["sk-ant-oat01-supersecretvalue".to_string()];
        let shown = format!("{state:?}");
        assert!(!shown.contains("supersecret"), "{shown}");
        assert!(shown.contains("1 redacted"), "{shown}");
    }

    #[test]
    fn ready_page_is_clickable() {
        assert_eq!(classify_before_click(&ready(), ORIGIN), PreClick::Ready);
    }

    #[test]
    fn unloaded_page_waits() {
        let mut s = ready();
        s.complete = false;
        assert_eq!(classify_before_click(&s, ORIGIN), PreClick::Wait);
    }

    #[test]
    fn login_page_is_not_signed_in() {
        let mut s = ready();
        s.login = 1;
        s.approve = 0;
        s.account = 0;
        assert!(matches!(
            classify_before_click(&s, ORIGIN),
            PreClick::Stop(StopReason::NotSignedIn(_))
        ));
    }

    #[test]
    fn foreign_origin_is_not_signed_in_and_reports_only_the_origin() {
        let mut s = ready();
        s.origin = "https://login.example.test".to_string();
        match classify_before_click(&s, ORIGIN) {
            PreClick::Stop(StopReason::NotSignedIn(why)) => {
                assert!(why.contains("https://login.example.test"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn ambiguous_or_premature_pages_stop() {
        let mut two = ready();
        two.approve = 2;
        assert!(matches!(
            classify_before_click(&two, ORIGIN),
            PreClick::Stop(StopReason::Unexpected(_))
        ));
        let mut shown = ready();
        shown.token_count = 1;
        assert!(matches!(
            classify_before_click(&shown, ORIGIN),
            PreClick::Stop(StopReason::Unexpected(_))
        ));
    }

    #[test]
    fn page_without_contract_hooks_keeps_waiting() {
        let mut s = ready();
        s.approve = 0;
        s.account = 0;
        assert_eq!(classify_before_click(&s, ORIGIN), PreClick::Wait);
        // Approve without a signed-in account is not enough either.
        let mut anon = ready();
        anon.account = 0;
        assert_eq!(classify_before_click(&anon, ORIGIN), PreClick::Wait);
    }

    #[test]
    fn devtools_port_file_parses() {
        assert_eq!(
            parse_devtools_active_port("40123\n/devtools/browser/abc-def\n"),
            Some((40123, "/devtools/browser/abc-def".to_string()))
        );
        assert_eq!(parse_devtools_active_port(""), None);
        assert_eq!(parse_devtools_active_port("0\n/x\n"), None);
        assert_eq!(parse_devtools_active_port("123\nnot-a-path\n"), None);
        assert_eq!(parse_devtools_active_port("abc\n/x\n"), None);
    }

    #[test]
    fn state_script_embeds_hooks_as_json_literals() {
        let hooks = ConsentHooks {
            login_required: "a\"b",
            ..ConsentHooks::CONTRACT
        };
        let script = state_script(&hooks, false);
        assert!(script.contains(r#""a\"b""#), "{script}");
    }

    #[test]
    fn page_state_parses_and_rejects_partial_objects() {
        let value = json!({"origin": ORIGIN, "complete": true, "login": 0, "account": 1,
            "approve": 1, "error": 0, "tokenCount": 0, "tokens": []});
        assert_eq!(parse_state(&value), Some(ready()));
        assert_eq!(parse_state(&json!({"origin": ORIGIN})), None);
        assert_eq!(parse_state(&Value::Null), None);
    }

    #[test]
    fn org_fingerprint_is_short_stable_and_hides_the_id() {
        let a = OrgFingerprint::of("org-alpha-1");
        assert_eq!(a, OrgFingerprint::of(" org-alpha-1 "));
        assert_ne!(a, OrgFingerprint::of("org-beta-2"));
        assert_eq!(a.as_str().len(), 12);
        assert!(!a.as_str().contains("alpha"));
    }

    #[test]
    fn probe_targets_are_limited_to_https_or_loopback() {
        let ok = |s: &str| probe_target_allowed(&Url::parse(s).unwrap());
        assert!(ok("https://api.example.test"));
        assert!(ok("http://127.0.0.1:8080"));
        assert!(ok("http://localhost:8080"));
        assert!(ok("http://[::1]:8080"));
        assert!(!ok("http://api.example.test"));
        assert!(!ok("http://10.0.0.5:8080"));
        assert!(!ok("ftp://127.0.0.1"));
    }

    #[test]
    fn user_message_ends_with_the_manual_fallback() {
        let message = CdpMintError::NoTokenIssued.user_message();
        assert!(message.ends_with(MANUAL_FALLBACK_HINT));
    }

    #[tokio::test]
    async fn probe_refuses_plaintext_remote_without_sending() {
        let token = SecretToken::new("sk-ant-oat01-abcdefghijklmnop".to_string());
        let err = probe_organization(&Url::parse("http://api.example.test").unwrap(), &token)
            .await
            .unwrap_err();
        assert!(matches!(err, CdpMintError::ProbeFailed(_)));
    }
}
