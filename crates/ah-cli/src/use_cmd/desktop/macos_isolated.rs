// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS isolated-executor-session routing (Computer-Use **M3.c**).
//!
//! # What the isolated session actually is on macOS
//!
//! M0.c Stage B measured this and the answer is narrower than the name
//! suggests. The private SkyLight create M0.c selected *does* make a session,
//! but it is a uid-0 `loginwindow` session with no `gui/<uid>` domain for
//! anybody — nothing is logged in, so nothing can be automated in it. The only
//! mechanism that yields a working Aqua session headlessly on macOS 26.5 is
//! **console auto-login for the executor account**, and a macOS guest admits
//! exactly one of those. So on macOS:
//!
//! * the isolated session is the *long-lived* Aqua session of the managed
//!   image's `agent-harbor` account, established at boot and outliving every
//!   SSH connection (Stage B proved the persistence), and
//! * isolation from the operator is provided by the **VM boundary**, not by a
//!   second session on the same machine. M3.c's outstanding task — "macOS
//!   isolated mode is supported only on the managed executor image family" —
//!   is a consequence of that, not a policy choice.
//!
//! # Why work is dispatched through launchd rather than just run
//!
//! TCC attributes a decision to the *responsible process*, not to the caller.
//! A process spawned from an SSH session is attributed to `sshd`, and the
//! managed image deliberately revokes the base image's blanket `sshd` grant
//! (M0.d), so an `ah` started over SSH is refused Accessibility no matter how
//! it is signed. A launchd job is its own responsible process, so TCC evaluates
//! the job's own code identity — the signed `dev.agentharbor.ah` bundle — and
//! the pre-granted row applies.
//!
//! That is why [`IsolatedSession::dispatch`] writes a per-invocation LaunchAgent
//! whose `ProgramArguments[0]` is the **signed bundle executable itself**.
//! Wrapping it in a shell script would move responsibility onto `/bin/sh` and
//! silently lose the grant, which is exactly the failure mode that is hard to
//! diagnose after the fact.
//!
//! # The two legs
//!
//! Every verb has the same shape:
//!
//! | Where the process runs | What routing means |
//! |------------------------|--------------------|
//! | already inside the session (the dispatched LaunchAgent) | call the `AXUIElement` / `CGEvent` substrate directly |
//! | anywhere else (an SSH child, the admin account) | `launchctl bootstrap gui/<uid>` a job that runs the same verb, and collect its JSON |
//!
//! [`IsolatedSession::running_inside`] tells the two apart, and the dispatched
//! job carries [`IN_SESSION_ENV`] so the inner leg can never recurse into a
//! second dispatch.
//!
//! # Why the reader is `AXUIElement` and not Appium Mac2
//!
//! [`super::provider`] routes macOS current-user reads through Appium Mac2.
//! Mac2 is XCTest: `WebDriverAgentMac` needs a **full Xcode**, and the managed
//! executor image's base ships Command Line Tools only. Inside the isolated
//! session the tree therefore comes from [`super::macos_substrate::desktop_tree`],
//! which speaks the same [`AccessibilityNode`] vocabulary — the two macOS
//! readers share [`super::macos_substrate::normalize_role`] and the
//! `/{app}/{role}[{index}]` path scheme precisely so a caller cannot tell which
//! one produced a tree.
//!
//! # Build the guest fresh; never re-provision one that has already logged in
//!
//! The image's Setup Assistant suppression works by seeding the executor
//! account's `com.apple.SetupAssistant.plist` **before that account's first
//! console login**. Build the image the documented way — with
//! `nix/vm-recipes/macos-executor/build-macos-executor-image.sh --name <fresh>`,
//! onto a guest cloned from the pinned base — and the suppression lands in time:
//! the account logs straight into Aqua, no `Setup Assistant -MiniBuddyYes`
//! process exists in the session, and every control the fixture's golden
//! contract names is reachable through `AXUIElement`.
//!
//! Re-running the provisioner against a *long-lived* guest whose executor
//! account has already reached the login window does not, and cannot: Setup
//! Assistant has already claimed a full-screen `loginwindow` window at layer
//! 2004, and from inside that session an application's `AXWindows` answers
//! `count = 1` with an element that is `CFEqual` to the *application* and
//! returns `kAXErrorAttributeUnsupported` (`-25205`) for position, size and
//! subrole. That looks exactly like "the reader is broken" or "this macOS build
//! vends no window element", and it is neither — it is a stale guest. Do not
//! debug [`super::macos_substrate`] for it; delete the guest and build a fresh
//! one.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::desktop_artifacts::ArtifactManifest;
use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::{Context, Result, anyhow, bail};

use super::macos_substrate::{MacAppSummary, WindowInfo};

/// Set in the dispatched LaunchAgent's environment. Its presence means "this
/// process *is* the in-session leg"; it is what stops a dispatch from
/// dispatching again.
pub const IN_SESSION_ENV: &str = "AH_MACOS_ISOLATED_IN_SESSION";

/// Overrides the image manifest location, for tests and for images that stage
/// the bundle somewhere else.
pub const MANIFEST_ENV: &str = "AH_MACOS_ISOLATED_MANIFEST";

/// Where `provision-macos-executor-image.sh` writes the manifest.
pub const DEFAULT_MANIFEST: &str = "/opt/agent-harbor/image-manifest.json";

/// Scratch directory for dispatched jobs' plists and captured output.
const DISPATCH_DIR: &str = "/var/tmp/agent-harbor/isolated";

/// How long a dispatched job may take before the dispatch is declared failed.
/// Generous: a cold AX read of a whole desktop is seconds, but a session that
/// has just come up is still starting hundreds of services.
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(180);

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// The managed executor image's long-lived Aqua session, as described by the
/// image manifest the provisioner wrote.
#[derive(Debug, Clone)]
pub struct IsolatedSession {
    /// The dedicated executor account (`agent-harbor`).
    pub account: String,
    /// Its uid — the `<uid>` in `gui/<uid>` and `launchctl asuser <uid>`.
    pub uid: u32,
    /// The signed bundle executable. Dispatched jobs run *this* path, because
    /// it is the code identity TCC holds the grant for.
    pub bundle_executable: PathBuf,
    /// The bundle identifier the grants are keyed to.
    pub identifier: String,
}

/// Path of the image manifest this process should read.
pub fn manifest_path() -> PathBuf {
    std::env::var_os(MANIFEST_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_MANIFEST))
}

impl IsolatedSession {
    /// Parse the manifest `provision-macos-executor-image.sh` wrote.
    pub fn from_manifest(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("read the executor image manifest at {}", path.display()))?;
        let doc: serde_json::Value = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse the executor image manifest at {}", path.display()))?;
        Self::from_manifest_value(&doc).with_context(|| {
            format!(
                "interpret the executor image manifest at {}",
                path.display()
            )
        })
    }

    /// Split out from [`Self::from_manifest`] so the shape can be unit-tested
    /// without a provisioned image on disk.
    pub fn from_manifest_value(doc: &serde_json::Value) -> Result<Self> {
        let account = doc["account"]["name"]
            .as_str()
            .ok_or_else(|| anyhow!("manifest has no account.name"))?
            .to_string();
        // The provisioner writes the uid as a string (it comes out of `dscl`),
        // but a hand-written manifest may well use a number. Accept both rather
        // than making the caller guess.
        let uid = match &doc["account"]["uid"] {
            serde_json::Value::String(s) => s.trim().parse::<u32>().ok(),
            serde_json::Value::Number(n) => n.as_u64().map(|v| v as u32),
            _ => None,
        }
        .ok_or_else(|| anyhow!("manifest has no usable account.uid"))?;
        let bundle_path = doc["bundle"]["path"]
            .as_str()
            .ok_or_else(|| anyhow!("manifest has no bundle.path"))?;
        let identifier = doc["bundle"]["identifier"]
            .as_str()
            .ok_or_else(|| anyhow!("manifest has no bundle.identifier"))?
            .to_string();
        // The manifest records the bundle directory; the executable inside it
        // is the stable `Contents/MacOS/ah` the provisioner installs.
        let bundle_executable = doc["bundle"]["executable"]
            .as_str()
            .map(|rel| PathBuf::from(bundle_path).join(rel))
            .unwrap_or_else(|| PathBuf::from(bundle_path).join("Contents/MacOS/ah"));

        Ok(Self {
            account,
            uid,
            bundle_executable,
            identifier,
        })
    }

    /// Whether the `gui/<uid>` domain exists — i.e. the account actually holds
    /// an Aqua session right now.
    ///
    /// This is the one property that cannot be inferred from the image: the
    /// manifest describes what was provisioned, `gui/<uid>` describes what is
    /// logged in.
    pub fn is_live(&self) -> bool {
        std::process::Command::new("/bin/launchctl")
            .args(["print", &format!("gui/{}", self.uid)])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Whether this process is the in-session leg.
    ///
    /// Authoritative signal is [`IN_SESSION_ENV`], which [`Self::dispatch`]
    /// sets on the job it creates. The euid comparison is the fallback for a
    /// process a human started inside the session by hand, and it is checked
    /// second so an explicit `AH_MACOS_ISOLATED_IN_SESSION=0` can force the
    /// dispatching leg for testing.
    pub fn running_inside(&self) -> bool {
        match std::env::var(IN_SESSION_ENV).as_deref() {
            Ok("1") => return true,
            Ok("0") => return false,
            _ => {}
        }
        current_euid() == self.uid
    }
}

/// Whether the caller selected the macOS isolated backend.
///
/// Deliberately explicit rather than inferred from "a manifest exists": the
/// managed image also runs current-user automation during provisioning, and a
/// command must not silently change which session it drives.
pub fn selected() -> bool {
    matches!(
        std::env::var("AH_DESKTOP_SESSION_BACKEND").as_deref(),
        Ok("macos-isolated")
    )
}

/// The isolated session to route through, or `None` when the caller did not ask
/// for one.
///
/// Errors — rather than returning `None` — when the backend *was* selected but
/// the image is not there, because silently falling back to the operator's own
/// desktop is the one outcome an isolated-mode caller must never get.
pub fn active() -> Result<Option<IsolatedSession>> {
    if !selected() {
        return Ok(None);
    }
    if !cfg!(target_os = "macos") {
        bail!("AH_DESKTOP_SESSION_BACKEND=macos-isolated is a macOS-only backend");
    }
    let path = manifest_path();
    if !path.exists() {
        bail!(
            "AH_DESKTOP_SESSION_BACKEND=macos-isolated needs a managed executor image, but \
             no image manifest exists at {}. Build one with \
             nix/vm-recipes/macos-executor/build-macos-executor-image.sh, or set {} to its \
             manifest.",
            path.display(),
            MANIFEST_ENV,
        );
    }
    Ok(Some(IsolatedSession::from_manifest(&path)?))
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

impl IsolatedSession {
    /// Run `ah <args>` inside the isolated session and return its stdout.
    ///
    /// The choreography is `launchctl bootstrap gui/<uid>` — see the module
    /// docs for why a launchd job rather than a plain `launchctl asuser` exec.
    pub fn dispatch(&self, args: &[String]) -> Result<String> {
        if !self.is_live() {
            bail!(
                "the executor account '{}' holds no Aqua session (gui/{} does not exist). \
                 On the managed image the session is established by console auto-login at \
                 boot; check /Library/Preferences/com.apple.loginwindow autoLoginUser.",
                self.account,
                self.uid,
            );
        }

        let label = format!(
            "dev.agentharbor.desktop-isolated.{}",
            uuid::Uuid::new_v4().simple()
        );
        let dir = PathBuf::from(DISPATCH_DIR);
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("create the dispatch directory {}", dir.display()))?;
        // The session's account has to be able to write into it, and the
        // dispatching leg may be root or the admin account.
        let _ = std::process::Command::new("/bin/chmod").arg("1777").arg(&dir).status();

        let plist_path = dir.join(format!("{label}.plist"));
        let out_path = dir.join(format!("{label}.out"));
        let err_path = dir.join(format!("{label}.err"));

        // launchd creates StandardOutPath/StandardErrorPath as *root*; a job
        // running as another user then cannot open them and dies with
        // `EX_CONFIG` (78) and no message anywhere. Create them first and hand
        // them to the account. (Same trap the M0.d doctor job documents.)
        std::fs::write(&out_path, b"")?;
        std::fs::write(&err_path, b"")?;
        for path in [&out_path, &err_path] {
            let _ = std::process::Command::new("/usr/sbin/chown")
                .arg(format!("{}:staff", self.account))
                .arg(path)
                .status();
            let _ = std::process::Command::new("/bin/chmod").arg("666").arg(path).status();
        }

        std::fs::write(
            &plist_path,
            self.job_plist(&label, args, &out_path, &err_path),
        )
        .with_context(|| format!("write the dispatch job {}", plist_path.display()))?;

        let domain = format!("gui/{}", self.uid);
        // A previous run of the same label cannot exist (the label carries a
        // fresh uuid), but booting out first is free and keeps a retried
        // dispatch from tripping over a half-reaped job.
        let _ = launchctl(&["bootout", &format!("{domain}/{label}")]);
        let bootstrap = launchctl(&["bootstrap", &domain, &plist_path.to_string_lossy()])?;
        if !bootstrap.status.success() {
            bail!(
                "launchctl bootstrap {domain} {} failed: {}",
                plist_path.display(),
                String::from_utf8_lossy(&bootstrap.stderr).trim(),
            );
        }

        let outcome = self.await_job(&domain, &label);
        let _ = launchctl(&["bootout", &format!("{domain}/{label}")]);

        let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
        let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();

        match outcome {
            Ok(0) => {
                // Leave the plist behind only on failure; a successful dispatch
                // should not accumulate files in the guest.
                let _ = std::fs::remove_file(&plist_path);
                let _ = std::fs::remove_file(&out_path);
                let _ = std::fs::remove_file(&err_path);
                Ok(stdout)
            }
            Ok(code) => bail!(
                "`ah {}` exited {code} inside the isolated session (gui/{}): {}",
                args.join(" "),
                self.uid,
                first_line(&stderr),
            ),
            Err(e) => bail!(
                "`ah {}` did not complete inside the isolated session (gui/{}): {e}{}",
                args.join(" "),
                self.uid,
                if stderr.trim().is_empty() {
                    String::new()
                } else {
                    format!("; stderr: {}", first_line(&stderr))
                },
            ),
        }
    }

    /// The per-invocation LaunchAgent.
    ///
    /// `ProgramArguments[0]` is the signed bundle executable *by design*: it is
    /// the code identity the image's TCC rows are keyed to, and it is what
    /// makes the job its own responsible process.
    fn job_plist(&self, label: &str, args: &[String], out: &Path, err: &Path) -> String {
        let mut program_args = String::new();
        program_args.push_str(&format!(
            "<string>{}</string>",
            xml_escape(&self.bundle_executable.to_string_lossy())
        ));
        for arg in args {
            program_args.push_str(&format!("<string>{}</string>", xml_escape(arg)));
        }
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>{program_args}</array>
<key>RunAtLoad</key><true/>
<key>AbandonProcessGroup</key><false/>
<key>EnvironmentVariables</key><dict>
  <key>{in_session}</key><string>1</string>
  <key>AH_DESKTOP_SESSION_BACKEND</key><string>macos-isolated</string>
  <key>{manifest_env}</key><string>{manifest}</string>
</dict>
<key>StandardOutPath</key><string>{out}</string>
<key>StandardErrorPath</key><string>{err}</string>
</dict></plist>
"#,
            label = xml_escape(label),
            program_args = program_args,
            in_session = IN_SESSION_ENV,
            manifest_env = MANIFEST_ENV,
            manifest = xml_escape(&manifest_path().to_string_lossy()),
            out = xml_escape(&out.to_string_lossy()),
            err = xml_escape(&err.to_string_lossy()),
        )
    }

    /// Poll `launchctl print` until the job reports an exit code.
    ///
    /// A `RunAtLoad` one-shot stays in the domain after it exits, with
    /// `last exit code = N`, which is the only place launchd publishes the
    /// status of a job it was not asked to keep alive.
    fn await_job(&self, domain: &str, label: &str) -> Result<i32> {
        let deadline = Instant::now() + DISPATCH_TIMEOUT;
        let target = format!("{domain}/{label}");
        loop {
            let printed = launchctl(&["print", &target])?;
            let text = String::from_utf8_lossy(&printed.stdout);
            if let Some(code) = parse_last_exit_code(&text) {
                return Ok(code);
            }
            if !printed.status.success() && !text.contains("state = ") {
                // The job vanished before publishing a status. launchd reaps a
                // one-shot that was booted out from under it this way.
                bail!("the dispatched job disappeared from {domain} before reporting a status");
            }
            if Instant::now() >= deadline {
                bail!("timed out after {}s", DISPATCH_TIMEOUT.as_secs());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// `last exit code = 0`, or `last exit code = 78: EX_CONFIG`.
///
/// Split out so the parse is unit-testable: launchd's spelling of this line is
/// the single point where a status can be silently misread as success.
pub(crate) fn parse_last_exit_code(printed: &str) -> Option<i32> {
    for line in printed.lines() {
        // Must scan every line: `launchctl print` emits a hundred of them and
        // this one is in the middle. Bailing out at the first non-matching line
        // makes the function answer "not finished yet" forever, which is a poll
        // that never terminates rather than a visible failure.
        let Some(rest) = line.trim().strip_prefix("last exit code = ") else {
            continue;
        };
        // `(never exited)` is what launchd prints for a job that has not run
        // yet — explicitly not a status.
        if rest.starts_with("(never") {
            return None;
        }
        return rest
            .split(|c: char| !c.is_ascii_digit() && c != '-')
            .find(|s| !s.is_empty())
            .and_then(|s| s.parse::<i32>().ok());
    }
    None
}

fn launchctl(args: &[&str]) -> Result<std::process::Output> {
    std::process::Command::new("/bin/launchctl")
        .args(args)
        .output()
        .with_context(|| format!("run launchctl {}", args.join(" ")))
}

fn first_line(text: &str) -> String {
    text.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("<no output>")
        .trim()
        .to_string()
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn current_euid() -> u32 {
    // SAFETY: geteuid(2) takes no arguments and has no failure mode.
    unsafe { libc::geteuid() }
}

// ---------------------------------------------------------------------------
// The argv each verb dispatches
// ---------------------------------------------------------------------------
//
// A dispatched job's argv is the contract between the outer and inner legs, and
// a mistake in it does not surface at the call site — it surfaces as a clap
// usage error written into a log file inside a guest, minutes later. So the
// spellings live in pure functions that `argv_the_cli_accepts` re-parses
// through the real `ah` parser.

pub(crate) fn tree_argv(app: Option<&str>, max_depth: u32) -> Vec<String> {
    let mut args = vec![
        "desktop".to_string(),
        "tree".to_string(),
        "--json".to_string(),
        "--max-depth".to_string(),
        max_depth.to_string(),
    ];
    if let Some(app) = app {
        args.push("--app".to_string());
        args.push(app.to_string());
    }
    args
}

/// `ah desktop sr-start` in the M3.b2 notification mode.
///
/// `--backend notification` is spelled out rather than left to `auto` on
/// purpose: the dispatched leg re-resolves the backend on the guest, and on an
/// image where the provider path is available `auto` would send the inner leg
/// down the M3.b1 path instead — turning a fallback test into a silent retest
/// of the thing it is meant to stand in for.
pub(crate) fn sr_start_notification_argv(app: &str, seconds: u64, socket: &Path) -> Vec<String> {
    vec![
        "desktop".to_string(),
        "sr-start".to_string(),
        "--backend".to_string(),
        "notification".to_string(),
        "--app".to_string(),
        app.to_string(),
        "--duration".to_string(),
        seconds.to_string(),
        "--socket".to_string(),
        socket.to_string_lossy().to_string(),
        "--json".to_string(),
    ]
}

pub(crate) fn action_argv(path: &str, action: &str, value: Option<&str>) -> Vec<String> {
    // `ah desktop action <path> <action>` — both positional.
    let mut args = vec![
        "desktop".to_string(),
        "action".to_string(),
        path.to_string(),
        action.to_string(),
    ];
    if let Some(value) = value {
        args.push("--value".to_string());
        args.push(value.to_string());
    }
    args
}

pub(crate) fn type_argv(text: &str) -> Vec<String> {
    vec!["desktop".to_string(), "type".to_string(), text.to_string()]
}

pub(crate) fn key_argv(combo: &str) -> Vec<String> {
    vec!["desktop".to_string(), "key".to_string(), combo.to_string()]
}

pub(crate) fn click_argv(x: f64, y: f64, button: &str) -> Vec<String> {
    vec![
        "desktop".to_string(),
        "click".to_string(),
        x.to_string(),
        y.to_string(),
        "--button".to_string(),
        button.to_string(),
    ]
}

/// `ah desktop screenshot` (M3.d).
///
/// `--json` is always spelled out, whatever the outer leg was asked for: the
/// dispatch boundary carries an [`ArtifactManifest`], and the outer leg decides
/// separately how to render it. A human-formatted inner leg would make the
/// outer one scrape prose for a path.
pub(crate) fn screenshot_argv(output: &Path, region: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "desktop".to_string(),
        "screenshot".to_string(),
        "--json".to_string(),
        "--output".to_string(),
        output.to_string_lossy().into_owned(),
    ];
    if let Some(region) = region {
        args.push("--region".to_string());
        args.push(region.to_string());
    }
    args
}

/// `ah desktop record` (M3.d).
pub(crate) fn record_argv(output: &Path, duration_secs: f64) -> Vec<String> {
    vec![
        "desktop".to_string(),
        "record".to_string(),
        "--json".to_string(),
        "--duration".to_string(),
        duration_secs.to_string(),
        "--output".to_string(),
        output.to_string_lossy().into_owned(),
    ]
}

/// `ah desktop windows`.
///
/// The *filters travel with the dispatch* rather than being applied to the
/// result on the way back. Both spellings would give the same answer, but only
/// this one keeps the inner leg the single authority on what a filter means —
/// an outer leg that re-implemented `--workspace` would be a second matcher
/// that could drift from the first, and the drift would show up as a window
/// list that is subtly wrong rather than as a failure.
///
/// `--json` is spelled out whatever the outer leg was asked for, exactly as for
/// the captures: what crosses the boundary is a typed listing, and the outer
/// leg decides separately how to render it.
pub(crate) fn windows_argv(
    app: Option<&str>,
    focused: bool,
    workspace: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "desktop".to_string(),
        "windows".to_string(),
        "--json".to_string(),
    ];
    if let Some(app) = app {
        args.push("--app".to_string());
        args.push(app.to_string());
    }
    if focused {
        args.push("--focused".to_string());
    }
    if let Some(workspace) = workspace {
        args.push("--workspace".to_string());
        args.push(workspace.to_string());
    }
    args
}

/// `ah desktop list-apps`.
pub(crate) fn list_apps_argv() -> Vec<String> {
    vec![
        "desktop".to_string(),
        "list-apps".to_string(),
        "--json".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// The routed verbs
// ---------------------------------------------------------------------------

impl IsolatedSession {
    /// The accessibility tree of `app` (or the whole isolated desktop).
    pub async fn fetch_tree(&self, app: Option<&str>, max_depth: u32) -> Result<AccessibilityNode> {
        if self.running_inside() {
            let app = app.map(str::to_string);
            return tokio::task::spawn_blocking(move || {
                super::macos_substrate::desktop_tree(app.as_deref(), max_depth)
            })
            .await?;
        }
        let stdout = self.dispatch(&tree_argv(app, max_depth))?;
        serde_json::from_str(&stdout).with_context(|| {
            format!(
                "parse the accessibility tree the isolated session produced ({} bytes)",
                stdout.len()
            )
        })
    }

    /// Invoke an accessibility action on the element at `path`.
    pub async fn perform_action(
        &self,
        path: &str,
        action: &str,
        value: Option<&str>,
    ) -> Result<()> {
        if self.running_inside() {
            let (path, action, value) = (
                path.to_string(),
                action.to_string(),
                value.map(str::to_string),
            );
            return tokio::task::spawn_blocking(move || {
                let element = super::macos_substrate::element_at_path(&path)?;
                match action.as_str() {
                    "set_value" => {
                        let value = value.ok_or_else(|| anyhow!("set_value needs a --value"))?;
                        element.set_string_attribute("AXValue", &value)
                    }
                    "focus" => element.set_focused(),
                    other => element.perform_action(&ax_action_name(other)),
                }
            })
            .await?;
        }
        self.dispatch(&action_argv(path, action, value)).map(|_| ())
    }

    /// Type `text` at the isolated session's keyboard focus.
    pub async fn type_text(&self, text: &str) -> Result<()> {
        if self.running_inside() {
            let text = text.to_string();
            return tokio::task::spawn_blocking(move || super::macos_substrate::type_text(&text))
                .await?;
        }
        self.dispatch(&type_argv(text)).map(|_| ())
    }

    /// Press a key combination in the isolated session.
    pub async fn press_key(&self, combo: &str) -> Result<()> {
        if self.running_inside() {
            let combo = combo.to_string();
            return tokio::task::spawn_blocking(move || super::macos_substrate::press_key(&combo))
                .await?;
        }
        self.dispatch(&key_argv(combo)).map(|_| ())
    }

    /// Click at absolute coordinates inside the isolated session.
    pub async fn click_at(&self, x: f64, y: f64, button: &str) -> Result<()> {
        if self.running_inside() {
            let button = button.to_string();
            return tokio::task::spawn_blocking(move || {
                super::macos_substrate::click_at(x, y, &button)
            })
            .await?;
        }
        self.dispatch(&click_argv(x, y, button)).map(|_| ())
    }

    /// Capture a screenshot of the isolated session's display (M3.d).
    ///
    /// Unlike the input verbs, this one has *no* in-session shortcut: it is
    /// only ever called from the dispatching leg, because the capture the
    /// in-session leg performs is the ordinary `ah desktop screenshot` code
    /// path in [`super::capture`] and routing back through here would dispatch
    /// a job from inside a job.
    pub async fn screenshot(
        &self,
        output: &Path,
        region: Option<&str>,
    ) -> Result<ArtifactManifest> {
        let stdout = self.dispatch(&screenshot_argv(output, region))?;
        parse_capture_manifest(&stdout, "screenshot")
    }

    /// List the isolated session's windows.
    ///
    /// Like the captures and unlike the input verbs, there is no in-session
    /// shortcut here: the caller ([`super::windows::WindowsArgs`]) only reaches
    /// this from the dispatching leg, because the in-session leg *is* the
    /// ordinary `ah desktop windows` code path and routing it back through here
    /// would dispatch a job from inside a job.
    pub async fn list_windows(
        &self,
        app: Option<&str>,
        focused: bool,
        workspace: Option<&str>,
    ) -> Result<Vec<WindowInfo>> {
        let stdout = self.dispatch(&windows_argv(app, focused, workspace))?;
        parse_window_listing(&stdout)
    }

    /// List the applications with a GUI presence in the isolated session.
    pub async fn list_apps(&self) -> Result<Vec<MacAppSummary>> {
        let stdout = self.dispatch(&list_apps_argv())?;
        parse_app_listing(&stdout)
    }

    /// Record the isolated session's display for `duration_secs` (M3.d).
    pub async fn record(&self, output: &Path, duration_secs: f64) -> Result<ArtifactManifest> {
        // Refuse here rather than after a 3-second round trip into the guest:
        // the inner leg would reject it too, but as an exit code and a line in
        // a log file inside a VM.
        let _ = super::macos_capture::video_argv(output, duration_secs)?;
        let stdout = self.dispatch(&record_argv(output, duration_secs))?;
        parse_capture_manifest(&stdout, "recording")
    }
}

/// Re-parse the window listing the in-session leg printed.
///
/// Same discipline as [`parse_capture_manifest`], and strictly stronger:
/// [`WindowInfo`] is a macOS-local type rather than a shared cross-platform one,
/// so it carries `deny_unknown_fields` and the boundary therefore rejects an
/// *added* field too — the one drift the capture boundary documents that it
/// cannot catch.
fn parse_window_listing(stdout: &str) -> Result<Vec<WindowInfo>> {
    serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "parse the window listing the isolated session produced ({} bytes): {}",
            stdout.len(),
            first_line(stdout),
        )
    })
}

/// Re-parse the application listing the in-session leg printed.
fn parse_app_listing(stdout: &str) -> Result<Vec<MacAppSummary>> {
    let apps: Vec<MacAppSummary> = serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "parse the application listing the isolated session produced ({} bytes): {}",
            stdout.len(),
            first_line(stdout),
        )
    })?;
    // Launch Services never names a process without a pid. A zero or negative
    // one means the listing was assembled from something other than the
    // enumeration this verb is defined by, and a caller that went on to address
    // that "application" would be addressing nothing.
    if let Some(bad) = apps.iter().find(|app| app.pid <= 0) {
        bail!(
            "the application listing the isolated session produced is invalid: \
             `{}` has pid {}",
            bad.name,
            bad.pid,
        );
    }
    Ok(apps)
}

/// Re-parse the manifest the in-session leg printed.
///
/// The dispatch boundary is where a schema drifts silently, so what crosses it
/// is deserialized through the shared M1.c type rather than read as JSON: an
/// inner leg that *renamed, dropped or mistyped* a field fails here, loudly,
/// instead of being handed to a caller who assumed the common one.
///
/// The one drift this does NOT catch: `ArtifactManifest`/`ArtifactEntry` carry
/// no `deny_unknown_fields`, so an inner leg that merely *added* a macOS-only
/// field would deserialize silently, the extra key being dropped. Catching that
/// needs the attribute on the shared type in `ah-domain-types`, which is a
/// cross-platform decision rather than one to make from the macOS side.
fn parse_capture_manifest(stdout: &str, what: &str) -> Result<ArtifactManifest> {
    let manifest: ArtifactManifest = serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "parse the {what} manifest the isolated session produced ({} bytes): {}",
            stdout.len(),
            first_line(stdout),
        )
    })?;
    manifest.validate().map_err(|e| {
        anyhow!("the {what} manifest the isolated session produced is invalid: {e}")
    })?;
    Ok(manifest)
}

/// Translate the provider-neutral action vocabulary into `AXUIElement` action
/// names, so a path+action pair means the same thing through either macOS
/// reader.
fn ax_action_name(action: &str) -> String {
    match action {
        "click" | "activate" | "press" => "AXPress".to_string(),
        "increment" => "AXIncrement".to_string(),
        "decrement" => "AXDecrement".to_string(),
        "confirm" => "AXConfirm".to_string(),
        "cancel" => "AXCancel".to_string(),
        "show_menu" => "AXShowMenu".to_string(),
        other if other.starts_with("AX") => other.to_string(),
        other => format!("AX{}{}", other[..1].to_uppercase(), &other[1..]),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_uid_is_accepted_as_string_or_number() {
        // The provisioner writes it as a string because it comes out of `dscl`.
        let from_string = IsolatedSession::from_manifest_value(&serde_json::json!({
            "account": { "name": "agent-harbor", "uid": "502" },
            "bundle": { "path": "/opt/agent-harbor/AgentHarbor.app", "identifier": "dev.agentharbor.ah" }
        }))
        .unwrap();
        assert_eq!(from_string.uid, 502);
        assert_eq!(
            from_string.bundle_executable,
            PathBuf::from("/opt/agent-harbor/AgentHarbor.app/Contents/MacOS/ah")
        );

        let from_number = IsolatedSession::from_manifest_value(&serde_json::json!({
            "account": { "name": "agent-harbor", "uid": 502 },
            "bundle": { "path": "/x.app", "identifier": "dev.agentharbor.ah", "executable": "Contents/MacOS/ah" }
        }))
        .unwrap();
        assert_eq!(from_number.uid, 502);
    }

    #[test]
    fn manifest_without_an_account_is_an_error_not_a_default() {
        let err = IsolatedSession::from_manifest_value(&serde_json::json!({
            "bundle": { "path": "/x.app", "identifier": "dev.agentharbor.ah" }
        }))
        .unwrap_err();
        assert!(format!("{err:#}").contains("account.name"), "{err:#}");
    }

    fn session() -> IsolatedSession {
        IsolatedSession {
            account: "agent-harbor".into(),
            uid: 502,
            bundle_executable: PathBuf::from("/opt/agent-harbor/AgentHarbor.app/Contents/MacOS/ah"),
            identifier: "dev.agentharbor.ah".into(),
        }
    }

    #[test]
    fn the_dispatched_job_runs_the_signed_bundle_itself() {
        // This is the assertion that keeps the TCC grant applying: if
        // ProgramArguments[0] ever becomes a shell or a wrapper, the job's
        // responsible process stops being the signed bundle and the grant is
        // silently lost.
        let plist = session().job_plist(
            "dev.agentharbor.desktop-isolated.test",
            &["desktop".into(), "tree".into(), "--json".into()],
            Path::new("/var/tmp/o"),
            Path::new("/var/tmp/e"),
        );
        let args_start = plist.find("<key>ProgramArguments</key>").expect("no ProgramArguments");
        let first = plist[args_start..].find("<string>").expect("no argv[0]") + args_start;
        assert!(
            plist[first..].starts_with(
                "<string>/opt/agent-harbor/AgentHarbor.app/Contents/MacOS/ah</string>"
            ),
            "argv[0] must be the signed bundle executable:\n{}",
            &plist[first..first + 120.min(plist.len() - first)]
        );
        assert!(plist.contains("<string>desktop</string><string>tree</string>"));
        // And the inner leg must know it is the inner leg.
        assert!(plist.contains(&format!("<key>{IN_SESSION_ENV}</key><string>1</string>")));
    }

    #[test]
    fn plist_escapes_arguments_that_would_break_the_xml() {
        let plist = session().job_plist(
            "l",
            &[
                "desktop".into(),
                "type".into(),
                "--text".into(),
                "a<b&c\"d".into(),
            ],
            Path::new("/var/tmp/o"),
            Path::new("/var/tmp/e"),
        );
        assert!(
            plist.contains("<string>a&lt;b&amp;c&quot;d</string>"),
            "{plist}"
        );
    }

    /// An abridged but faithfully shaped `launchctl print gui/<uid>/<label>`.
    ///
    /// The status line is deliberately *not* first: the real output is about a
    /// hundred lines and this one sits in the middle, so a parser that stops
    /// scanning at the first line it does not recognise reads every finished
    /// job as "still running" and polls until the dispatch times out. That is
    /// not hypothetical — it is the bug this fixture was written for.
    const LAUNCHCTL_PRINT: &str = "\
gui/502/dev.agentharbor.desktop-isolated.abc = {
\tactive count = 0
\tpath = /var/tmp/agent-harbor/isolated/dev.agentharbor.desktop-isolated.abc.plist
\tstate = not running
\tprogram = /opt/agent-harbor/AgentHarbor.app/Contents/MacOS/ah
\tlast exit code = 0
\tenvironment = {
\t\tAH_MACOS_ISOLATED_IN_SESSION => 1
\t}
}";

    #[test]
    fn exit_code_is_read_from_the_middle_of_launchctl_print() {
        assert_eq!(parse_last_exit_code(LAUNCHCTL_PRINT), Some(0));
        assert_eq!(
            parse_last_exit_code(
                &LAUNCHCTL_PRINT.replace("last exit code = 0", "last exit code = 78: EX_CONFIG")
            ),
            Some(78)
        );
        // A job that has not run yet must not be read as success.
        assert_eq!(
            parse_last_exit_code(
                &LAUNCHCTL_PRINT.replace("last exit code = 0", "last exit code = (never exited)")
            ),
            None
        );
        // ... and one that is still running publishes no status line at all.
        assert_eq!(
            parse_last_exit_code(
                &LAUNCHCTL_PRINT
                    .replace("\tlast exit code = 0\n", "")
                    .replace("state = not running", "state = running")
            ),
            None
        );
    }

    #[test]
    fn every_argv_the_dispatcher_builds_is_one_the_cli_accepts() {
        // The outer leg hands these to a LaunchAgent inside a guest. A flag that
        // does not exist surfaces there as a clap usage error in a log file
        // minutes later, with the dispatch reported only as a non-zero exit —
        // so the spellings are re-parsed here through the real `ah` parser.
        use clap::Parser;

        for argv in [
            tree_argv(None, 10),
            tree_argv(Some("Fixture"), 3),
            action_argv("/Fixture/window[0]/push button[2]", "click", None),
            action_argv("/Fixture/window[0]/text[0]", "set_value", Some("hello")),
            type_argv("hello world"),
            key_argv("cmd+c"),
            click_argv(12.0, 34.5, "left"),
            screenshot_argv(Path::new("/var/tmp/agent-harbor/isolated/shot.png"), None),
            screenshot_argv(
                Path::new("/var/tmp/agent-harbor/isolated/shot.png"),
                Some("0,0,320,240"),
            ),
            record_argv(Path::new("/var/tmp/agent-harbor/isolated/clip.mov"), 3.0),
            windows_argv(None, false, None),
            windows_argv(Some("Fixture"), true, Some("/Users/agent-harbor/work")),
            list_apps_argv(),
        ] {
            let mut command = vec!["ah".to_string()];
            command.extend(argv.iter().cloned());
            crate::Cli::try_parse_from(&command)
                .unwrap_or_else(|e| panic!("`ah {}` is not valid: {e}", argv.join(" ")));
        }
    }

    /// The dispatched capture must always ask the inner leg for JSON,
    /// regardless of how the outer leg was invoked. If it ever stopped, the
    /// outer leg would be parsing "Screenshot saved to ..." as a manifest.
    #[test]
    fn a_dispatched_capture_always_asks_for_json() {
        for argv in [
            screenshot_argv(Path::new("/var/tmp/shot.png"), None),
            record_argv(Path::new("/var/tmp/clip.mov"), 3.0),
        ] {
            assert!(
                argv.contains(&"--json".to_string()),
                "{} must carry --json",
                argv.join(" ")
            );
            // And the output path must survive verbatim: the outer leg tells
            // the caller where the file is, and it learns that from here.
            assert!(
                argv.iter().any(|a| a.starts_with("/var/tmp/")),
                "{} lost its --output",
                argv.join(" ")
            );
        }
    }

    /// A manifest that does not satisfy the shared M1.c schema must not cross
    /// the dispatch boundary. This is the check that keeps `ah desktop
    /// screenshot` on macOS describing its artifacts in the same vocabulary
    /// Linux does.
    #[test]
    fn a_manifest_that_is_not_the_shared_schema_does_not_cross_the_boundary() {
        let good = r#"{
          "sessionId": "macos-isolated-agent-harbor",
          "hostId": "guest",
          "artifactsDir": "/var/tmp/agent-harbor/isolated",
          "artifacts": [{
            "type": "screenshot",
            "path": "/var/tmp/agent-harbor/isolated/shot.png",
            "mimeType": "image/png",
            "createdAt": "2026-09-19T00:00:00Z",
            "dimensions": [1024, 768],
            "sizeBytes": 65536
          }]
        }"#;
        let manifest = parse_capture_manifest(good, "screenshot").unwrap();
        assert_eq!(manifest.artifacts[0].dimensions, Some([1024, 768]));

        // A screenshot with no dimensions is exactly what a capture that never
        // decoded would report, and the schema says it is not a screenshot.
        let dimensionless = good.replace("\"dimensions\": [1024, 768],", "");
        let err = parse_capture_manifest(&dimensionless, "screenshot").unwrap_err().to_string();
        assert!(err.contains("must have dimensions"), "{err}");

        // Prose instead of JSON — what a dispatched leg that stopped honouring
        // `--json` would print.
        let err = parse_capture_manifest("Screenshot saved to /var/tmp/shot.png\n", "screenshot")
            .unwrap_err()
            .to_string();
        assert!(err.contains("parse the screenshot manifest"), "{err}");
    }

    /// The dispatched listings must ask for JSON and must carry their filters
    /// into the guest. Either omission is silent: without `--json` the outer leg
    /// parses "3 window(s) found." as a listing, and without the filters it
    /// reports the *whole* session's windows to a caller who asked for one
    /// application's focused window — an answer that is wrong rather than
    /// missing, which is the failure shape this route exists to prevent.
    #[test]
    fn a_dispatched_listing_always_asks_for_json_and_carries_its_filters() {
        for argv in [windows_argv(None, false, None), list_apps_argv()] {
            assert!(
                argv.contains(&"--json".to_string()),
                "{} must carry --json",
                argv.join(" ")
            );
        }

        let filtered = windows_argv(Some("Fixture"), true, Some("/work/branch-a"));
        for expected in [
            "--app",
            "Fixture",
            "--focused",
            "--workspace",
            "/work/branch-a",
        ] {
            assert!(
                filtered.contains(&expected.to_string()),
                "{} lost {expected}",
                filtered.join(" ")
            );
        }
        // ... and a flag that was not asked for must not appear: `--focused`
        // takes no value, so a dispatcher that always passed it would narrow
        // every listing to one window and look like an empty desktop.
        assert!(
            !windows_argv(Some("Fixture"), false, None).contains(&"--focused".to_string()),
            "--focused was invented"
        );
    }

    /// A window listing that is not [`WindowInfo`] must not cross the dispatch
    /// boundary. The `deny_unknown_fields` clause is the half the capture
    /// boundary cannot have: `ArtifactManifest` is shared cross-platform, so an
    /// inner leg that merely *added* a field deserializes there silently. These
    /// types are macOS-local, so an added field fails here.
    #[test]
    fn a_window_listing_that_is_not_the_shared_shape_does_not_cross_the_boundary() {
        let good = r#"[{
          "app": "Fixture",
          "title": "Agent Harbor Fixture",
          "document": null,
          "focused": true,
          "bounds": [0.0, 0.0, 480.0, 320.0]
        }]"#;
        let windows = parse_window_listing(good).unwrap();
        assert_eq!(windows[0].app, "Fixture");
        assert!(windows[0].focused);
        assert_eq!(windows[0].bounds, Some([0.0, 0.0, 480.0, 320.0]));

        // Prose instead of JSON — what an inner leg that stopped honouring
        // `--json` prints. This is the same shape as the human rendering the
        // verb emits without the flag, so it is not a hypothetical.
        let err = parse_window_listing(
            "Fixture: \"Agent Harbor Fixture\" *focused*\n\n1 window(s) found.\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("parse the window listing"), "{err}");

        // A renamed field: `app` is not optional, so this cannot pass as an
        // entry with a default.
        let renamed = good.replace("\"app\"", "\"application\"");
        assert!(
            parse_window_listing(&renamed).is_err(),
            "a renamed field crossed"
        );

        // A mistyped field: bounds as strings is what a leg that stringified
        // its geometry would emit, and the numbers would then be unusable.
        let mistyped = good.replace(
            "[0.0, 0.0, 480.0, 320.0]",
            "[\"0\", \"0\", \"480\", \"320\"]",
        );
        assert!(
            parse_window_listing(&mistyped).is_err(),
            "a mistyped field crossed"
        );

        // An added field: caught here, unlike at the capture boundary.
        let extended = good.replace(
            "\"focused\": true",
            "\"focused\": true, \"axSubrole\": \"AXStandardWindow\"",
        );
        assert!(
            parse_window_listing(&extended).is_err(),
            "an added field crossed"
        );
    }

    /// The same, for `list-apps`, plus the one semantic clause: Launch Services
    /// never names a process without a pid, so a listing that carries one is
    /// not the enumeration this verb is defined by.
    #[test]
    fn an_application_listing_that_is_not_the_shared_shape_does_not_cross_the_boundary() {
        let good = r#"[{ "name": "Fixture", "pid": 1234 }]"#;
        let apps = parse_app_listing(good).unwrap();
        assert_eq!(
            apps,
            vec![MacAppSummary {
                name: "Fixture".into(),
                pid: 1234
            }]
        );

        let err = parse_app_listing("Fixture (pid 1234)\n\n1 application(s).\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("parse the application listing"), "{err}");

        let err = parse_app_listing(r#"[{ "name": "Fixture", "pid": 0 }]"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("has pid 0"), "{err}");

        // The Linux `AppInfo` shape, which is what a leg that reached for the
        // cross-platform-looking type would print. There is no shared schema
        // here, and silently accepting the other one would invent the claim
        // that there is.
        let linux_shape =
            r#"[{ "name": "Fixture", "role": "application", "states": [], "childCount": 1 }]"#;
        assert!(
            parse_app_listing(linux_shape).is_err(),
            "the Linux shape crossed"
        );
    }

    #[test]
    fn action_vocabulary_maps_onto_ax_action_names() {
        assert_eq!(ax_action_name("click"), "AXPress");
        assert_eq!(ax_action_name("activate"), "AXPress");
        assert_eq!(ax_action_name("AXRaise"), "AXRaise");
        assert_eq!(ax_action_name("show_menu"), "AXShowMenu");
    }
}
