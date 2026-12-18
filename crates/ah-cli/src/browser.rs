// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI commands intentionally print user-facing output.

//! `ah browser` lifecycle and health-check commands.
//!
//! M2 binds the shared automation-session registry to browser profiles. The
//! profile lock is a small JSON file at `<profile-root>/.ah-browser.lock`; it
//! records the alive host PID and the instance ID so concurrent `new` callers
//! can report the existing instance deterministically.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ah_automation_sessions::{
    Entity, EntityKind, NewEntity, ProcessRef, Registry, read_process_info,
};
use ah_domain_types::multi_os::OperatingSystem;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use chrono::Utc;
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::sleep;
use url::Url;
use wait_timeout::ChildExt;

const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 30 * 60;
const MAX_IDLE_TIMEOUT_SECS: u64 = 24 * 60 * 60;
// Keep browser lifecycle startup aligned with desktop-session startup. Five
// seconds proved too short when a full workspace run delayed the parent after
// spawning the host, allowing it to publish a registration for an exited PID.
const DEFAULT_BROWSER_REGISTRATION_TIMEOUT_SECS: u64 = 30;
const BROWSER_REGISTRATION_TIMEOUT_ENV: &str = "AH_BROWSER_REGISTRATION_TIMEOUT_SECS";
use crate::browser_profile_lock::{
    BrowserProfileLock, PROFILE_LOCK_FILE, ProfileLockError, ReservedProfileLock,
    remove_lock_if_matches, rewrite_profile_lock, try_acquire_profile_lock,
};
const EXIT_UNAVAILABLE: i32 = 69;
const EXIT_TEMPFAIL: i32 = 75;
const EXIT_DOCTOR_FAILED: i32 = 2;
const EXIT_TIMEOUT: i32 = 124;
const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 60;
const MIN_COMMAND_TIMEOUT_SECS: u64 = 5;
const MAX_NETWORK_DURATION_SECS: u64 = 120;
const ELECTRON_WORKER_TIMEOUT_GRACE: Duration = Duration::from_secs(2);
const DEFAULT_BROWSER_VIEWPORT_WIDTH: u32 = 1280;
const DEFAULT_BROWSER_VIEWPORT_HEIGHT: u32 = 900;
const MAX_BROWSER_VIEWPORT_DIMENSION: u32 = 8192;
const WAITED_SCREENSHOT_SETTLE_MS: u64 = 1000;
const LOCAL_SCRIPT_RUNTIME: &str = include_str!("browser_local_runtime.js");
const PLAYWRIGHT_SCRIPT_RUNTIME: &str = include_str!("browser_playwright_runtime.js");
const USAGE_SCRIPT_RUNTIME: &str = include_str!("browser_usage_runtime.js");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserViewport {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Default for BrowserViewport {
    fn default() -> Self {
        Self {
            width: DEFAULT_BROWSER_VIEWPORT_WIDTH,
            height: DEFAULT_BROWSER_VIEWPORT_HEIGHT,
        }
    }
}

impl std::str::FromStr for BrowserViewport {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        let (width, height) = raw.trim().split_once(['x', 'X']).ok_or_else(|| {
            "--viewport-size must be WIDTHxHEIGHT, for example 390x844".to_string()
        })?;
        let width = parse_browser_viewport_dimension(width.trim(), "width")?;
        let height = parse_browser_viewport_dimension(height.trim(), "height")?;
        Ok(Self { width, height })
    }
}

fn parse_browser_viewport_dimension(raw: &str, label: &str) -> std::result::Result<u32, String> {
    let value: u32 = raw
        .parse()
        .map_err(|_| format!("--viewport-size {label} must be a positive integer"))?;
    if value == 0 || value > MAX_BROWSER_VIEWPORT_DIMENSION {
        return Err(format!(
            "--viewport-size {label} must be between 1 and {MAX_BROWSER_VIEWPORT_DIMENSION}"
        ));
    }
    Ok(value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoctorCanaryMode {
    Electron,
    Local,
}

const DOCTOR_CANARY_START_URL: &str = "about:blank";

impl DoctorCanaryMode {
    fn from_env() -> Self {
        if std::env::var("AH_BROWSER_DOCTOR_CANARY_MODE").as_deref() == Ok("local") {
            Self::Local
        } else {
            Self::Electron
        }
    }

    fn is_local(self) -> bool {
        self == Self::Local
    }
}

#[derive(Debug, Clone, Args)]
#[command(name = "browser")]
pub struct BrowserArgs {
    #[command(subcommand)]
    pub command: BrowserCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum BrowserCommands {
    /// Manage long-lived browser automation instances
    Instance(InstanceArgs),

    /// Run browser automation health checks
    Doctor(DoctorArgs),

    /// Run a JavaScript/TypeScript browser automation script
    #[command(name = "run-script")]
    RunScript(RunScriptArgs),

    /// Capture a page screenshot
    Screenshot(ScreenshotArgs),

    /// Dump a page DOM or accessibility snapshot
    Dom(DomArgs),

    /// Evaluate JavaScript in a page
    Eval(EvalArgs),

    /// Capture page network activity
    Network(NetworkArgs),

    /// Handoffs of live pages to a person (`ah.requestHumanAttention`) and
    /// their measurements
    Handoffs(HandoffsArgs),

    /// Run the live real-site suite: read-only flows against the sites of the
    /// operator's user-level suite file, each classified pass, challenge or
    /// block (never in CI)
    #[command(name = "real-sites")]
    RealSites(crate::browser_real_sites::RealSitesArgs),

    /// The captcha solver of the organization: re-enable one an overcharge
    /// suspended (an administrator's step)
    #[command(name = "captcha-solver")]
    CaptchaSolver(crate::browser_captcha::CaptchaSolverArgs),

    /// Hidden lifecycle host process used by `instance new`.
    #[command(name = "internal-host", hide = true)]
    Host(HostArgs),

    /// Hidden: one run of the daemon's browser host for an agent session
    /// (`crate::browser_session::DaemonBrowserHosts`); the request is a JSON
    /// document on stdin, the outcome one JSON line on stdout.
    #[command(name = "internal-run", hide = true)]
    InternalRun,

    /// Hidden probe used by Rust tests for deterministic doctor launch checks.
    #[command(name = "internal-electron-probe", hide = true)]
    ElectronProbe,

    /// Hidden probe used by Rust tests for deterministic doctor canary checks.
    #[command(name = "internal-canary-probe", hide = true)]
    CanaryProbe {
        #[arg(long)]
        profile_root: PathBuf,
    },
}

impl BrowserArgs {
    pub async fn run(self, global_json: bool) -> Result<()> {
        match self.command {
            BrowserCommands::Instance(args) => args.run(global_json).await,
            BrowserCommands::Doctor(args) => {
                let json = args.json || global_json;
                let report = args.run_report().await?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                } else {
                    print_doctor_report(&report);
                }
                if !report.ok {
                    std::process::exit(EXIT_DOCTOR_FAILED);
                }
                Ok(())
            }
            BrowserCommands::RunScript(mut args) => {
                args.json |= global_json;
                args.run().await
            }
            BrowserCommands::Screenshot(mut args) => {
                args.json |= global_json;
                args.run().await
            }
            BrowserCommands::Dom(mut args) => {
                args.json |= global_json;
                args.run().await
            }
            BrowserCommands::Eval(mut args) => {
                args.json |= global_json;
                args.run().await
            }
            BrowserCommands::Network(mut args) => {
                args.json |= global_json;
                args.run().await
            }
            BrowserCommands::Handoffs(args) => args.run(global_json).await,
            BrowserCommands::RealSites(args) => args.run(global_json).await,
            BrowserCommands::CaptchaSolver(args) => args.run(global_json).await,
            BrowserCommands::Host(args) => args.run().await,
            BrowserCommands::InternalRun => internal_run().await,
            BrowserCommands::ElectronProbe => Ok(()),
            BrowserCommands::CanaryProbe { profile_root } => {
                let chromium_dir = profile_root.join("browsers").join("chromium");
                ensure_readable_dir(&chromium_dir)
            }
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct HandoffsArgs {
    #[command(subcommand)]
    pub command: HandoffsCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum HandoffsCommands {
    /// List recorded handoffs, newest first, with their timings
    List(HandoffsListArgs),
    /// Export recorded handoffs as JSON or CSV
    Export(HandoffsExportArgs),
}

/// Filters shared by `ah browser handoffs list` and `export`.
#[derive(Debug, Clone, Args)]
pub struct HandoffsFilterArgs {
    /// Only handoffs on this site (host name)
    #[arg(long, value_name = "HOST")]
    pub site: Option<String>,
    /// Only handoffs raised at or after this time (RFC 3339)
    #[arg(long, value_name = "TIME", value_parser = parse_rfc3339)]
    pub since: Option<chrono::DateTime<Utc>>,
    /// At most this many of the most recent requests are read
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u32).range(1..=100_000))]
    pub limit: u32,
}

#[derive(Debug, Clone, Args)]
pub struct HandoffsListArgs {
    #[command(flatten)]
    pub filter: HandoffsFilterArgs,
    /// Print the records as a JSON array
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum HandoffsExportFormat {
    Json,
    Csv,
}

#[derive(Debug, Clone, Args)]
pub struct HandoffsExportArgs {
    #[command(flatten)]
    pub filter: HandoffsFilterArgs,
    /// Output format
    #[arg(long, value_enum, default_value = "json")]
    pub format: HandoffsExportFormat,
    /// Write to this file instead of stdout
    #[arg(long, value_name = "PATH")]
    pub output: Option<PathBuf>,
}

fn parse_rfc3339(raw: &str) -> std::result::Result<chrono::DateTime<Utc>, String> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|at| at.with_timezone(&Utc))
        .map_err(|error| format!("{raw:?} is not an RFC 3339 time: {error}"))
}

impl HandoffsFilterArgs {
    async fn load(&self) -> Result<Vec<crate::browser_handoff::HandoffRecord>> {
        crate::browser_handoff::load_handoffs_from_env(&crate::browser_handoff::HandoffQuery {
            site: self.site.clone(),
            since: self.since,
            limit: self.limit,
        })
        .await
    }
}

impl HandoffsArgs {
    async fn run(self, global_json: bool) -> Result<()> {
        match self.command {
            HandoffsCommands::List(args) => {
                let records = args.filter.load().await?;
                if args.json || global_json {
                    let rows: Vec<Value> = records.iter().map(|r| r.to_json()).collect();
                    write_browser_stdout_line(&serde_json::to_string_pretty(&rows)?)?;
                    return Ok(());
                }
                if records.is_empty() {
                    eprintln!("No handoffs recorded.");
                }
                let secs = |value: Option<f64>| {
                    value.map(|v| format!("{v:.0}s")).unwrap_or_else(|| "-".to_string())
                };
                for record in &records {
                    write_browser_stdout_line(&format!(
                        "{}  {:<24} {:<13} {:<9} takeover {:>6}  person {:>6}  completed {}",
                        record.challenge_raised_at.format("%Y-%m-%d %H:%M:%S"),
                        record.site,
                        record.kind,
                        serde_json::to_value(record.outcome)?.as_str().unwrap_or_default(),
                        secs(record.challenge_to_takeover_secs),
                        secs(record.person_secs),
                        record.completed.map(|c| if c { "yes" } else { "no" }).unwrap_or("-"),
                    ))?;
                }
                Ok(())
            }
            HandoffsCommands::Export(args) => {
                let records = args.filter.load().await?;
                let body = match args.format {
                    HandoffsExportFormat::Csv => crate::browser_handoff::handoffs_csv(&records),
                    HandoffsExportFormat::Json => {
                        let mut text = serde_json::to_string_pretty(&json!({
                            "exported_at": Utc::now().to_rfc3339(),
                            "sites": crate::browser_handoff::site_summaries(&records),
                            "handoffs": records.iter().map(|r| r.to_json()).collect::<Vec<_>>(),
                        }))?;
                        text.push('\n');
                        text
                    }
                };
                match args.output {
                    Some(path) => fs::write(&path, body)
                        .with_context(|| format!("writing {}", path.display()))?,
                    None => {
                        let mut stdout = std::io::stdout().lock();
                        stdout.write_all(body.as_bytes())?;
                        stdout.flush()?;
                    }
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct InstanceArgs {
    #[command(subcommand)]
    pub command: InstanceCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum InstanceCommands {
    /// Create a browser instance for a profile
    New(NewInstanceArgs),
    /// List alive browser instances
    List(ListInstancesArgs),
    /// Show one browser instance
    Info(InfoInstanceArgs),
    /// Attach the current shell to an instance for implicit targeting
    Attach(AttachInstanceArgs),
    /// Start a subshell with AH_BROWSER_INSTANCE exported
    Shell(ShellInstanceArgs),
    /// Kill browser instances
    Kill(KillInstanceArgs),
}

impl InstanceArgs {
    async fn run(self, global_json: bool) -> Result<()> {
        // Inside an agent session the session's instances live in the
        // daemon's browser host (`crate::browser_session`).
        if let Some(client) = crate::browser_session::SessionBrowserClient::from_env()? {
            return crate::browser_session::run_instance_command(client, self.command, global_json)
                .await;
        }
        match self.command {
            InstanceCommands::New(mut args) => {
                args.json |= global_json;
                args.run().await
            }
            InstanceCommands::List(mut args) => {
                args.json |= global_json;
                args.run()
            }
            InstanceCommands::Info(mut args) => {
                args.json |= global_json;
                args.run()
            }
            InstanceCommands::Attach(args) => args.run(),
            InstanceCommands::Shell(args) => args.run(),
            InstanceCommands::Kill(args) => args.run(global_json),
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct NewInstanceArgs {
    /// Profile name to bind for the instance
    #[arg(long)]
    pub profile: String,

    /// Friendly name for later lookup
    #[arg(long)]
    pub name: Option<String>,

    /// Idle timeout in seconds; 0 disables host-side idle reaping
    #[arg(long, default_value_t = DEFAULT_IDLE_TIMEOUT_SECS)]
    pub idle_timeout: u64,

    /// Start an interactive shell with AH_BROWSER_INSTANCE exported
    #[arg(long)]
    pub start_shell: bool,

    /// Show the instance's browser window on the desktop (for example so a
    /// person can sign in before an agent drives the page). Decided here:
    /// an instance cannot be switched between hidden and shown later.
    #[arg(long)]
    pub headed: bool,

    /// Browser viewport size as WIDTHxHEIGHT for the instance's page
    #[arg(long, value_name = "WxH")]
    pub viewport_size: Option<BrowserViewport>,

    /// Emit JSON instead of the bare instance ID
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ListInstancesArgs {
    /// Filter by profile name
    #[arg(long)]
    pub profile: Option<String>,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct InfoInstanceArgs {
    /// Instance ID or friendly name
    pub id_or_name: String,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct AttachInstanceArgs {
    /// Instance ID or friendly name
    pub id_or_name: String,
}

#[derive(Debug, Clone, Args)]
pub struct ShellInstanceArgs {
    /// Instance ID or friendly name
    pub id_or_name: String,
}

#[derive(Debug, Clone, Args)]
pub struct KillInstanceArgs {
    /// Instance IDs or friendly names
    pub targets: Vec<String>,

    /// Kill all alive browser instances
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    /// Profile name. If omitted, an implicit live instance may supply it.
    #[arg(long)]
    pub profile: Option<String>,

    /// Existing instance ID or friendly name
    #[arg(long)]
    pub instance: Option<String>,

    /// Create a fresh lifecycle instance before running doctor
    #[arg(long)]
    pub new: bool,

    /// Optional service name or URL whose entrypoint should be reachable
    #[arg(long)]
    pub service: Option<String>,

    /// Overall timeout in seconds
    #[arg(long, default_value_t = 60)]
    pub timeout: u64,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct RunScriptArgs {
    /// Script path. Reads stdin when omitted. With `--pack`, the name of one
    /// of the pack's scripts.
    pub script_path: Option<PathBuf>,

    /// Run a script of this installed or bundled site pack (`<pack>` or
    /// `<extension>/<pack>`) instead of a file: SCRIPT_PATH names the script.
    /// The pack runs only when it is signed or a person approved this exact
    /// version, and only on its declared domains.
    #[arg(long, value_name = "PACK")]
    pub pack: Option<String>,

    /// The real-site suite's judgement of the page a pack's script leaves
    /// (`browser_real_sites_flow.js` with `CFG.health = "after"`): run by the
    /// host in the pack's run, on that page, before the run's end clears it,
    /// and reported as the run's `site_pack_after` event
    /// (Browser-Command.md § "Site packs' health checks"). Internal.
    #[arg(long, value_name = "FILE", requires = "pack", hide = true)]
    pub pack_after: Option<PathBuf>,

    /// Profile name used when resolving or auto-creating an instance
    #[arg(long)]
    pub profile: Option<String>,

    /// Optional service shortcut used for profile discovery
    #[arg(long)]
    pub service: Option<String>,

    /// Existing instance ID or friendly name
    #[arg(long)]
    pub instance: Option<String>,

    /// Create a fresh lifecycle instance before running the script
    #[arg(long)]
    pub new: bool,

    /// Directory where script artifacts are materialized
    #[arg(long)]
    pub output_dir: Option<PathBuf>,

    /// Request a headed browser window when a fresh instance is created
    #[arg(long)]
    pub headed: bool,

    /// Browser viewport size as WIDTHxHEIGHT, for example 390x844
    #[arg(long, value_name = "WxH")]
    pub viewport_size: Option<BrowserViewport>,

    /// Per-command timeout in seconds
    #[arg(long, default_value_t = DEFAULT_COMMAND_TIMEOUT_SECS)]
    pub timeout: u64,

    /// Operating system the script runs against. When set to an OS other than
    /// the host's (e.g. `linux` on macOS), the script is dispatched to a named
    /// reusable guest VM instead of the local runtime. Omitted (or equal to
    /// the host OS) runs locally.
    #[arg(long = "os", value_enum, value_name = "linux|macos|windows")]
    pub os: Option<OperatingSystem>,

    /// Name of the reusable guest VM to run in when `--os` selects a remote
    /// guest. Defaults to `ah-browser-linux` for Linux guests.
    #[arg(long)]
    pub label: Option<String>,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ScreenshotArgs {
    /// Profile name used when resolving or auto-creating an instance
    #[arg(long)]
    pub profile: Option<String>,

    /// Existing instance ID or friendly name
    #[arg(long)]
    pub instance: Option<String>,

    /// Create a fresh lifecycle instance before running the command
    #[arg(long)]
    pub new: bool,

    /// Optional service shortcut used for profile discovery
    #[arg(long)]
    pub service: Option<String>,

    /// URL to capture. Optional with a durable instance: omitted, the command
    /// acts on the instance's current page without navigating.
    #[arg(long)]
    pub url: Option<String>,

    /// Output PNG file
    #[arg(long)]
    pub output: PathBuf,

    /// Request a headed browser window when a fresh instance is created
    #[arg(long)]
    pub headed: bool,

    /// Browser viewport size as WIDTHxHEIGHT, for example 390x844
    #[arg(long, value_name = "WxH")]
    pub viewport_size: Option<BrowserViewport>,

    /// Capture the full scroll extent
    #[arg(long)]
    pub full_page: bool,

    /// Wait for a CSS selector, or text=<literal>, before capturing
    #[arg(long)]
    pub wait_for: Option<String>,

    /// Per-command timeout in seconds
    #[arg(long, default_value_t = DEFAULT_COMMAND_TIMEOUT_SECS)]
    pub timeout: u64,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct DomArgs {
    /// Profile name used when resolving or auto-creating an instance
    #[arg(long)]
    pub profile: Option<String>,

    /// Existing instance ID or friendly name
    #[arg(long)]
    pub instance: Option<String>,

    /// Create a fresh lifecycle instance before running the command
    #[arg(long)]
    pub new: bool,

    /// Optional service shortcut used for profile discovery
    #[arg(long)]
    pub service: Option<String>,

    /// URL to inspect. Optional with a durable instance: omitted, the command
    /// acts on the instance's current page without navigating.
    #[arg(long)]
    pub url: Option<String>,

    /// Return an accessibility snapshot
    #[arg(long)]
    pub accessibility: bool,

    /// Show the browser window when this command creates the instance
    #[arg(long)]
    pub headed: bool,

    /// Return rendered HTML
    #[arg(long)]
    pub html: bool,

    /// Scope DOM output to a selector
    #[arg(long)]
    pub selector: Option<String>,

    /// Browser viewport size as WIDTHxHEIGHT, for example 390x844
    #[arg(long, value_name = "WxH")]
    pub viewport_size: Option<BrowserViewport>,

    /// Wait for a CSS selector, or text=<literal>, before dumping DOM
    #[arg(long)]
    pub wait_for: Option<String>,

    /// Optional output file
    #[arg(long)]
    pub output: Option<PathBuf>,

    /// Per-command timeout in seconds
    #[arg(long, default_value_t = DEFAULT_COMMAND_TIMEOUT_SECS)]
    pub timeout: u64,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct EvalArgs {
    /// Profile name used when resolving or auto-creating an instance
    #[arg(long)]
    pub profile: Option<String>,

    /// Existing instance ID or friendly name
    #[arg(long)]
    pub instance: Option<String>,

    /// Create a fresh lifecycle instance before running the command
    #[arg(long)]
    pub new: bool,

    /// Optional service shortcut used for profile discovery
    #[arg(long)]
    pub service: Option<String>,

    /// URL to evaluate against. Optional with a durable instance: omitted, the command
    /// acts on the instance's current page without navigating.
    #[arg(long)]
    pub url: Option<String>,

    /// JavaScript expression or async arrow function
    #[arg(long)]
    pub js: String,

    /// Show the browser window when this command creates the instance
    #[arg(long)]
    pub headed: bool,

    /// Wait for a CSS selector, or text=<literal>, before evaluating
    #[arg(long)]
    pub wait_for: Option<String>,

    /// Browser viewport size as WIDTHxHEIGHT, for example 390x844
    #[arg(long, value_name = "WxH")]
    pub viewport_size: Option<BrowserViewport>,

    /// Per-command timeout in seconds
    #[arg(long, default_value_t = DEFAULT_COMMAND_TIMEOUT_SECS)]
    pub timeout: u64,

    /// Emit JSON envelope
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct NetworkArgs {
    /// Profile name used when resolving or auto-creating an instance
    #[arg(long)]
    pub profile: Option<String>,

    /// Existing instance ID or friendly name
    #[arg(long)]
    pub instance: Option<String>,

    /// Create a fresh lifecycle instance before running the command
    #[arg(long)]
    pub new: bool,

    /// Optional service shortcut used for profile discovery
    #[arg(long)]
    pub service: Option<String>,

    /// URL to navigate to. Optional with a durable instance: omitted, the command
    /// acts on the instance's current page without navigating.
    #[arg(long)]
    pub url: Option<String>,

    /// Regex used to filter captured request URLs
    #[arg(long)]
    pub filter: Option<String>,

    /// Show the browser window when this command creates the instance
    #[arg(long)]
    pub headed: bool,

    /// Browser viewport size as WIDTHxHEIGHT, for example 390x844
    #[arg(long, value_name = "WxH")]
    pub viewport_size: Option<BrowserViewport>,

    /// Include base64 request/response bodies where supported
    #[arg(long)]
    pub include_body: bool,

    /// Capture duration in seconds
    #[arg(long, default_value_t = 10)]
    pub duration: u64,

    /// Per-command timeout in seconds
    #[arg(long, default_value_t = DEFAULT_COMMAND_TIMEOUT_SECS)]
    pub timeout: u64,

    /// Optional output file
    #[arg(long)]
    pub output: Option<PathBuf>,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct HostArgs {
    #[arg(long)]
    pub id: String,

    #[arg(long)]
    pub profile_root: PathBuf,

    #[arg(long, default_value_t = DEFAULT_IDLE_TIMEOUT_SECS)]
    pub idle_timeout: u64,

    /// Run the Electron automation host and keep the instance's page open
    /// (see `browser_host`); without it the host is a keepalive only.
    #[arg(long)]
    pub durable: bool,

    /// Show the durable instance's window.
    #[arg(long)]
    pub headed: bool,

    /// The durable instance's viewport.
    #[arg(long, value_name = "WxH")]
    pub viewport_size: Option<BrowserViewport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowserDoctorReport {
    pub profile: String,
    pub profile_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub ok: bool,
    pub checks: Vec<DoctorCheck>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub name: &'static str,
    pub status: DoctorCheckStatus,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DoctorCheckStatus {
    Pass,
    Fail,
    Skipped,
}

impl DoctorCheck {
    fn pass(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            status: DoctorCheckStatus::Pass,
            message: message.into(),
        }
    }

    fn fail(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            status: DoctorCheckStatus::Fail,
            message: message.into(),
        }
    }

    fn skipped(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            status: DoctorCheckStatus::Skipped,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowserDoctorHealth {
    pub profiles: Vec<BrowserDoctorReport>,
    pub error: Option<String>,
}

impl NewInstanceArgs {
    async fn run(self) -> Result<()> {
        let created = create_instance(CreateInstanceOptions {
            profile: self.profile,
            name: self.name,
            idle_timeout: Duration::from_secs(validate_idle_timeout(self.idle_timeout)?),
            headed: self.headed,
            durable: true,
            viewport: self.viewport_size.unwrap_or_default(),
        })
        .await?;

        if self.start_shell {
            print_shell_banner(&created);
            std::process::exit(spawn_instance_shell(&created)?);
        }

        if self.json {
            println!("{}", serde_json::to_string_pretty(&entity_json(&created))?);
        } else {
            println!("{}", created.id);
        }

        Ok(())
    }
}

impl ListInstancesArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Browser)?;
        let mut entities = registry.list()?;
        if let Some(profile) = self.profile {
            entities.retain(|entity| entity.profile == profile);
        }
        entities.sort_by(|a, b| a.id.cmp(&b.id));

        if self.json {
            let rows: Vec<Value> = entities.iter().map(entity_json).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "instances": rows }))?
            );
            return Ok(());
        }

        if entities.is_empty() {
            println!("No browser instances found.");
            return Ok(());
        }

        println!("{:<18} {:<18} {:<16} PID", "ID", "NAME", "PROFILE");
        for entity in entities {
            println!(
                "{:<18} {:<18} {:<16} {}",
                entity.id,
                entity.name.as_deref().unwrap_or("-"),
                entity.profile,
                entity.pid
            );
        }

        Ok(())
    }
}

impl InfoInstanceArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Browser)?;
        let entity = match registry.get(&self.id_or_name)? {
            Some(entity) => entity,
            None => {
                eprintln!("Browser instance not found: {}", self.id_or_name);
                std::process::exit(EXIT_UNAVAILABLE);
            }
        };

        let view = instance_view(&entity);
        let current_url = view.endpoint.as_ref().and_then(durable_current_url);
        let json = entity_json_with_url(&entity, current_url.as_deref());
        if self.json {
            println!("{}", serde_json::to_string_pretty(&json)?);
        } else {
            println!("ID:        {}", entity.id);
            println!("Name:      {}", entity.name.as_deref().unwrap_or("-"));
            println!("Profile:   {}", entity.profile);
            println!("PID:       {}", entity.pid);
            println!("Idle:      {}s", entity.idle_timeout_seconds);
            println!("Mode:      {}", view.mode);
            println!("Headed:    {}", if view.headed { "yes" } else { "no" });
            println!(
                "URL:       {}",
                json["current_url"].as_str().unwrap_or("about:blank")
            );
            println!(
                "State:     {}",
                json["loaded_state"].as_str().unwrap_or("-")
            );
        }

        Ok(())
    }
}

impl AttachInstanceArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Browser)?;
        let owner = owner_process_ref()?;
        let entity = match registry.attach(&self.id_or_name, owner) {
            Ok(entity) => entity,
            Err(ah_automation_sessions::Error::NotFound(_)) => {
                eprintln!("Browser instance not found: {}", self.id_or_name);
                std::process::exit(EXIT_UNAVAILABLE);
            }
            Err(err) => return Err(err.into()),
        };
        println!(
            "Attached ah browser instance: {} (profile: {})",
            display_entity_name(&entity),
            entity.profile
        );
        Ok(())
    }
}

impl ShellInstanceArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Browser)?;
        let entity = match registry.get(&self.id_or_name)? {
            Some(entity) => entity,
            None => {
                eprintln!("Browser instance not found: {}", self.id_or_name);
                std::process::exit(EXIT_UNAVAILABLE);
            }
        };
        print_shell_banner(&entity);
        std::process::exit(spawn_instance_shell(&entity)?);
    }
}

impl KillInstanceArgs {
    fn run(self, json: bool) -> Result<()> {
        if (self.all && !self.targets.is_empty()) || (!self.all && self.targets.is_empty()) {
            bail!("pass at least one instance ID/name, or use --all");
        }

        let registry = Registry::open(EntityKind::Browser)?;
        let targets = if self.all {
            registry.list()?.into_iter().map(|entity| entity.id).collect()
        } else {
            self.targets
        };

        let mut killed = Vec::new();
        let mut missing = Vec::new();
        for target in targets {
            match kill_one(&registry, &target)? {
                Some(id) => killed.push(id),
                None => {
                    if !json {
                        eprintln!(
                            "Warning: browser instance not found or already reaped: {target}"
                        );
                    }
                    missing.push(target);
                }
            }
        }

        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "killed": killed,
                    "missing": missing,
                }))?
            );
        }

        Ok(())
    }
}

impl DoctorArgs {
    async fn run_report(&self) -> Result<BrowserDoctorReport> {
        self.run_report_with_canary_mode(DoctorCanaryMode::from_env()).await
    }

    async fn run_report_with_canary_mode(
        &self,
        canary_mode: DoctorCanaryMode,
    ) -> Result<BrowserDoctorReport> {
        let registry = Registry::open(EntityKind::Browser)?;
        let instance = if self.new {
            let profile = self.profile.clone().unwrap_or_else(|| "default".to_string());
            Some(
                // Doctor's canary starts its own Electron on the profile, so
                // its instance must not hold one open.
                create_instance(CreateInstanceOptions {
                    profile,
                    name: None,
                    idle_timeout: Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS),
                    headed: false,
                    durable: false,
                    viewport: BrowserViewport::default(),
                })
                .await?,
            )
        } else {
            resolve_target_instance(&registry, self.instance.as_deref(), self.profile.as_deref())?
        };

        let profile_name = instance
            .as_ref()
            .map(|entity| entity.profile.clone())
            .or_else(|| self.profile.clone())
            .unwrap_or_else(|| "default".to_string());

        if let Some(entity) = instance.as_ref() {
            let _ = registry.touch(&entity.id);
        }

        let profile_dir = agent_browser_profiles::resolve_profile_dir(Some(&profile_name))
            .with_context(|| format!("resolving browser profile '{profile_name}'"))?;
        let mut checks = Vec::new();

        let profile = match validate_profile(&profile_name, &profile_dir) {
            Ok(profile) => {
                checks.push(DoctorCheck::pass(
                    "profile_metadata",
                    format!(
                        "profile '{}' loaded from {}",
                        profile.name,
                        profile.path.display()
                    ),
                ));
                Some(profile)
            }
            Err(err) => {
                checks.push(DoctorCheck::fail("profile_metadata", err.to_string()));
                None
            }
        };

        checks.push(check_electron_launch(canary_mode).await);

        if let Some(profile) = profile.as_ref() {
            checks.push(check_profile_canary(&profile.path, self.timeout, canary_mode).await);
        } else {
            checks.push(DoctorCheck::skipped(
                "profile_bound_canary",
                "profile metadata failed",
            ));
        }

        if let Some(service) = self.service.as_deref() {
            match operator_only_service_site(profile.as_ref(), service) {
                // The probe is a request from this profile's machine like
                // any other; an operator-only site is not contacted.
                Some(site) => checks.push(DoctorCheck::skipped(
                    "service_entrypoint",
                    format!("{site} is operator-only in this profile's siteModes; not contacted"),
                )),
                None => checks.push(check_service_entrypoint(service, self.timeout).await),
            }
        } else {
            checks.push(DoctorCheck::skipped(
                "service_entrypoint",
                "no --service supplied",
            ));
        }

        let ok = checks.iter().all(|check| check.status != DoctorCheckStatus::Fail);
        Ok(BrowserDoctorReport {
            profile: profile_name,
            profile_path: profile_dir.display().to_string(),
            instance_id: instance.map(|entity| entity.id),
            ok,
            checks,
        })
    }
}

impl RunScriptArgs {
    async fn run(self) -> Result<()> {
        // Remote-guest dispatch: when `--os` names an OS other than the host's,
        // run the script inside a named reusable guest VM instead of the local
        // runtime. When `--os` is absent or equals the host OS, fall through to
        // the unchanged local path below.
        if let Some(guest_os) = crate::browser_guest::guest_dispatch_target(self.os) {
            if self.pack.is_some() {
                // A guest runs the Playwright backend, which cannot confine a
                // run to the pack's domains.
                bail!(
                    "--pack does not run in a guest VM (--os): only the Electron automation host confines a pack to its domains"
                );
            }
            return run_script_in_guest(self, guest_os).await;
        }

        let timeout = validate_command_timeout(self.timeout)?;
        let service = self.service.clone();
        // A site pack's script (`--pack`): inside an agent session the
        // daemon's browser host runs the gate on its own store, so only the
        // names travel; otherwise the gate runs here, before anything is
        // launched, and the script is the pack's own bytes.
        let pack = match self.pack.as_deref() {
            None => None,
            Some(reference) => {
                if self.service.is_some() {
                    bail!(
                        "--pack runs the pack's own script; --service cannot be combined with it"
                    );
                }
                let script_name = self
                    .script_path
                    .as_deref()
                    .and_then(Path::to_str)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| anyhow!("--pack needs the name of one of the pack's scripts"))?
                    .to_string();
                Some((reference.to_string(), script_name))
            }
        };
        let mut options = BrowserScriptOptions::default();
        let mut pack_run = None;
        let script = match &pack {
            Some((reference, script_name))
                if crate::browser_session::SessionBrowserClient::from_env()?.is_some() =>
            {
                if self.pack_after.is_some() {
                    // The real-site suite, its only user, never runs in an
                    // agent session (`browser_real_sites`).
                    bail!("--pack-after does not run inside an agent session");
                }
                options.session_site_pack =
                    Some(ah_rest_server::browser_hosts::BrowserRunSitePack {
                        pack: reference.clone(),
                        script: script_name.clone(),
                    });
                String::new()
            }
            Some((reference, script_name)) => {
                let profile = resolve_profile_seed(self.profile.as_deref(), None)?;
                let gated = crate::browser_site_pack::gate(reference, script_name, &profile)
                    .await
                    .map_err(|refusal| anyhow!("{refusal}"))?;
                options.site_pack = Some(gated.scope.clone());
                if let Some(path) = &self.pack_after {
                    options.site_pack_after = Some(
                        fs::read_to_string(path)
                            .with_context(|| format!("reading --pack-after {}", path.display()))?,
                    );
                }
                let script = gated.script.clone();
                pack_run = Some(gated);
                script
            }
            None => {
                let user_script = read_user_script(self.script_path.as_deref())?;
                prepare_browser_script(service.as_deref(), &user_script)?
            }
        };
        let output_dir = self.output_dir.clone().unwrap_or_else(default_artifact_output_dir);
        let mut run = BrowserCommandRun::prepare(CommandRunOptions {
            command: "run-script",
            profile: self.profile,
            service: self.service,
            instance: self.instance,
            new_instance: self.new,
            headed: self.headed,
            timeout,
            viewport: self.viewport_size,
            acts_on_current_page: false,
            exact_name: None,
        })
        .await?;

        let execution = execute_browser_script(&mut run, &script, options)
            .await
            .unwrap_or_else(BrowserScriptExecution::from_error);
        if let Some(pack_run) = &pack_run {
            crate::browser_site_pack::audit_run(pack_run, &run.profile_name, &execution.events);
        }
        let artifacts = materialize_artifacts(&execution.artifacts, &output_dir)?;
        let result = json!({ "payload": execution.result.clone().unwrap_or(Value::Null) });
        run.finish(
            self.json,
            result,
            artifacts,
            execution.events,
            execution.error,
            vec![format!("artifacts_dir={}", output_dir.display())],
        )
    }
}

/// `ah browser internal-run`: one run for the daemon's browser host
/// (`crate::browser_session::DaemonBrowserHosts`). The daemon starts this
/// process outside the session's sandbox, with [`DAEMON_HOSTED_ENV`] set and
/// the session's id in `AH_SESSION_ID`; it runs the script exactly as a
/// local `ah browser` would (site modes, the script sandbox and handoffs
/// through the notification store included) on the instance named
/// `instance_name`, and prints the outcome as one JSON line. An instance
/// this run had to create for a run that does not keep it is removed
/// afterwards, so the profile is free again.
async fn internal_run() -> Result<()> {
    // Take the daemon's attestation key out of the environment before
    // anything is started (`crate::browser_handoff::daemon_host_attestation_key`).
    let _ = crate::browser_handoff::daemon_host_attestation_key();
    let mut input = String::new();
    std::io::stdin()
        .take(crate::browser_session::MAX_INTERNAL_RUN_REQUEST_BYTES)
        .read_to_string(&mut input)
        .context("reading the run request")?;
    let request: crate::browser_session::InternalRunRequest =
        serde_json::from_str(&input).context("parsing the run request")?;
    if request.run.timeout_ms == 0 {
        bail!("the run's timeout must be positive");
    }
    let timeout = Duration::from_millis(request.run.timeout_ms);
    let keep = request.run.keep;
    let mut run = BrowserCommandRun::prepare(CommandRunOptions {
        command: "run-script",
        profile: Some(request.run.profile.clone()),
        service: None,
        instance: None,
        new_instance: keep,
        headed: request.run.headed,
        timeout,
        viewport: request.run.viewport.map(|size| BrowserViewport {
            width: size.width,
            height: size.height,
        }),
        acts_on_current_page: request.run.acts_on_current_page,
        exact_name: Some(request.instance_name.clone()),
    })
    .await?;
    let mut options = BrowserScriptOptions {
        include_body: request.run.include_body,
        ..Default::default()
    };
    // A session's `run-script --pack`: the gate runs here, outside the
    // session's sandbox, on the daemon's own store and database, and the
    // script is the pack's own bytes (`crate::browser_site_pack`).
    let mut pack_run = None;
    let mut refusal = None;
    let script = match &request.run.site_pack {
        None => request.run.script.clone(),
        Some(_) if !request.run.script.is_empty() => {
            refusal = Some((
                "INVALID_ARGUMENT",
                "a site pack's run carries no script".to_string(),
            ));
            String::new()
        }
        Some(pack) => {
            match crate::browser_site_pack::gate(&pack.pack, &pack.script, &request.run.profile)
                .await
            {
                Ok(gated) => {
                    options.site_pack = Some(gated.scope.clone());
                    let script = gated.script.clone();
                    pack_run = Some(gated);
                    script
                }
                Err(refused) => {
                    refusal = Some((refused.code, refused.message));
                    String::new()
                }
            }
        }
    };
    let execution = match refusal {
        Some((code, message)) => BrowserScriptExecution {
            result: None,
            artifacts: Vec::new(),
            events: Vec::new(),
            error: Some(BrowserScriptError {
                code: code.to_string(),
                message,
                refusal: None,
            }),
        },
        None => execute_browser_script(&mut run, &script, options)
            .await
            .unwrap_or_else(BrowserScriptExecution::from_error),
    };
    if let Some(pack_run) = &pack_run {
        crate::browser_site_pack::audit_run(pack_run, &run.profile_name, &execution.events);
    }
    if run.instance_created && !keep {
        let registry = Registry::open(EntityKind::Browser)?;
        if let Err(error) = kill_one(&registry, &run.instance_id) {
            tracing::warn!(instance = %run.instance_id, %error, "could not remove the run's instance");
        }
    }
    let outcome = crate::browser_session::internal_run_outcome(&run, keep, &execution);
    write_browser_stdout_line(&serde_json::to_string(&outcome)?)
}

/// Result of running `ah browser run-script` inside a guest VM.
struct GuestRunOutcome {
    exit_code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Dispatch `ah browser run-script` to a named reusable guest VM.
///
/// Ensures the guest is running, copies the (unwrapped) user script in, runs
/// `ah browser run-script` inside the guest against the Playwright backend, and
/// copies the produced artifacts back to the host `--output-dir`. The guest's
/// captured stdout/stderr and exit code are surfaced to the host caller.
async fn run_script_in_guest(args: RunScriptArgs, guest_os: OperatingSystem) -> Result<()> {
    if guest_os != OperatingSystem::Linux {
        bail!(
            "`ah browser run-script --os {}` is not supported yet; only `--os linux` \
             dispatches to a guest VM",
            match guest_os {
                OperatingSystem::Linux => "linux",
                OperatingSystem::Macos => "macos",
                OperatingSystem::Windows => "windows",
            }
        );
    }
    // Validate the timeout on the host so bad input fails fast and identically
    // to the local path.
    let timeout = validate_command_timeout(args.timeout)?;
    let user_script = read_user_script(args.script_path.as_deref())?;
    let host_output_dir = args.output_dir.clone().unwrap_or_else(default_artifact_output_dir);
    fs::create_dir_all(&host_output_dir).with_context(|| {
        format!(
            "creating host artifact output dir {}",
            host_output_dir.display()
        )
    })?;

    let guest_name = args
        .label
        .clone()
        .unwrap_or_else(|| crate::browser_guest::DEFAULT_LINUX_GUEST_NAME.to_string());
    let profile = args.profile.clone();
    let service = args.service.clone();
    let headed = args.headed;
    let json = args.json;
    let viewport = args.viewport_size;
    let timeout_secs = args.timeout;
    let out_dir = host_output_dir.clone();

    // All VM-orchestrator calls are synchronous and may use blocking clients,
    // so run the whole guest interaction off the async runtime (mirrors
    // `AgentStartArgs::run`'s `spawn_blocking` orchestration).
    let outcome = tokio::task::spawn_blocking(move || -> Result<GuestRunOutcome> {
        run_script_in_guest_blocking(
            &guest_name,
            &user_script,
            profile.as_deref(),
            service.as_deref(),
            headed,
            json,
            viewport,
            timeout_secs,
            timeout,
            &out_dir,
        )
    })
    .await
    .map_err(|e| anyhow!("browser guest task panicked: {e}"))??;

    // Surface the guest's output to the host caller (mirror the local path,
    // which prints the JSON/text produced by the runtime).
    if !outcome.stdout.is_empty() {
        std::io::stdout().write_all(&outcome.stdout).ok();
        std::io::stdout().flush().ok();
    }
    if !outcome.stderr.is_empty() {
        std::io::stderr().write_all(&outcome.stderr).ok();
        std::io::stderr().flush().ok();
    }
    if outcome.exit_code != 0 {
        bail!(
            "in-guest `ah browser run-script` exited with status {}",
            outcome.exit_code
        );
    }
    println!("artifacts_dir={}", host_output_dir.display());
    Ok(())
}

/// Synchronous body of [`run_script_in_guest`]: everything that touches the VM
/// orchestrator. Runs on a blocking thread.
#[allow(clippy::too_many_arguments)]
fn run_script_in_guest_blocking(
    guest_name: &str,
    user_script: &str,
    profile: Option<&str>,
    service: Option<&str>,
    headed: bool,
    json: bool,
    viewport: Option<BrowserViewport>,
    timeout_secs: u64,
    timeout: Duration,
    host_output_dir: &Path,
) -> Result<GuestRunOutcome> {
    use ah_vm::ExecOptions;

    let (orchestrator, vm_id) = crate::browser_guest::ensure_linux_guest(guest_name)?;

    let run_id = uuid::Uuid::now_v7().simple().to_string();
    let guest_work = format!("/tmp/ah-browser-run-{run_id}");
    let guest_script = format!("{guest_work}/script.js");
    let guest_out = format!("{guest_work}/out");

    // Create the guest working + output directories.
    orchestrator
        .exec(
            &vm_id,
            &["mkdir", "-p", &guest_out],
            &ExecOptions::default(),
        )
        .with_context(|| format!("creating guest working dir {guest_work}"))?;

    // Stage the raw (un-wrapped) user script on the host, then copy it in. The
    // guest's own `ah browser run-script` re-applies `prepare_browser_script`
    // (via `--service`), so we must not wrap it twice here.
    let host_script = std::env::temp_dir().join(format!("ah-browser-guest-script-{run_id}.js"));
    fs::write(&host_script, user_script)
        .with_context(|| format!("staging guest script at {}", host_script.display()))?;
    let copy_result = orchestrator
        .copy_to_vm(&vm_id, &host_script, &guest_script)
        .with_context(|| format!("copying script into guest at {guest_script}"));
    let _ = fs::remove_file(&host_script);
    copy_result?;

    // Build the in-guest command. Note: `--os` is intentionally omitted so the
    // guest runs locally (no recursive dispatch).
    let timeout_str = timeout_secs.to_string();
    let viewport_str = viewport.map(|vp| format!("{}x{}", vp.width, vp.height));
    let mut cmd: Vec<&str> = vec![
        "ah",
        "browser",
        "run-script",
        &guest_script,
        "--output-dir",
        &guest_out,
        "--timeout",
        &timeout_str,
    ];
    if let Some(profile) = profile {
        cmd.push("--profile");
        cmd.push(profile);
    }
    if let Some(service) = service {
        cmd.push("--service");
        cmd.push(service);
    }
    if headed {
        cmd.push("--headed");
    }
    if let Some(viewport_str) = viewport_str.as_deref() {
        cmd.push("--viewport-size");
        cmd.push(viewport_str);
    }
    if json {
        cmd.push("--json");
    }

    // Force the Playwright backend inside the guest. The guest image provides
    // chromium + PLAYWRIGHT_CHROMIUM_EXECUTABLE via its Phase-1 defaults.
    let mut env = std::collections::HashMap::new();
    env.insert("AH_BROWSER_SCRIPT_BACKEND", "playwright");

    // Run through a LOGIN shell (`bash -lc`) so the guest's Phase-1 environment
    // — `NODE_PATH` (the playwright node package), `PLAYWRIGHT_BROWSERS_PATH`,
    // etc., exported from `/etc/profile` / `/etc/set-environment` — is in scope.
    // A bare `limactl shell`/SSH exec is not a login shell and would not source
    // those, so `require('playwright')` inside the guest would fail. Each arg is
    // single-quoted (with embedded quotes escaped) so paths/args pass verbatim.
    let quoted: Vec<String> =
        cmd.iter().map(|a| format!("'{}'", a.replace('\'', "'\\''"))).collect();
    let login_cmd = format!("exec {}", quoted.join(" "));
    let shell_cmd: Vec<&str> = vec!["bash", "-lc", &login_cmd];

    let exec_opts = ExecOptions {
        cwd: Some(&guest_work),
        env,
        user: None,
        // Give the in-guest command a little headroom over the script timeout.
        timeout: Some(timeout + ELECTRON_WORKER_TIMEOUT_GRACE),
    };
    let result = orchestrator
        .exec(&vm_id, &shell_cmd, &exec_opts)
        .with_context(|| "running `ah browser run-script` inside guest".to_string())?;

    // Copy artifacts back regardless of the exit code so failures still yield
    // whatever partial output the guest produced.
    if let Err(err) = orchestrator.copy_from_vm(&vm_id, &guest_out, host_output_dir) {
        tracing::warn!(error = %err, guest_out = %guest_out, "copying guest artifacts back to host failed");
    }

    // Best-effort cleanup of the guest working directory.
    let _ = orchestrator.exec(&vm_id, &["rm", "-rf", &guest_work], &ExecOptions::default());

    Ok(GuestRunOutcome {
        exit_code: result.exit_code,
        stdout: result.stdout,
        stderr: result.stderr,
    })
}

impl ScreenshotArgs {
    async fn run(self) -> Result<()> {
        let timeout = validate_command_timeout(self.timeout)?;
        ensure_output_can_be_created(&self.output)?;
        let output_dir = output_parent_dir(&self.output)?;
        let artifact_name = output_file_name(&self.output)?;
        let script = screenshot_command_script(
            self.url.as_deref(),
            timeout,
            self.wait_for.as_deref(),
            &artifact_name,
            self.full_page,
        )?;
        let mut run = BrowserCommandRun::prepare(CommandRunOptions {
            command: "screenshot",
            profile: self.profile,
            service: self.service,
            instance: self.instance,
            new_instance: self.new,
            headed: self.headed,
            timeout,
            viewport: self.viewport_size,
            acts_on_current_page: self.url.is_none(),
            exact_name: None,
        })
        .await?;
        let execution = execute_browser_script(&mut run, &script, BrowserScriptOptions::default())
            .await
            .unwrap_or_else(BrowserScriptExecution::from_error);
        let artifacts = materialize_artifacts(&execution.artifacts, &output_dir)?;
        let mut error = execution.error;
        let (width, height) = if error.is_none() {
            match validate_screenshot_output(&self.output, self.wait_for.is_some()) {
                Ok(dimensions) => dimensions,
                Err(err) => {
                    error = Some(BrowserScriptError {
                        code: "ARTIFACT_INVALID".to_string(),
                        message: err.to_string(),
                        refusal: None,
                    });
                    (0, 0)
                }
            }
        } else {
            (0, 0)
        };
        let payload = json!({
            "path": self.output.display().to_string(),
            "width": width,
            "height": height,
            "full_page": self.full_page,
        });
        run.finish(
            self.json,
            with_payload_fields(payload),
            artifacts,
            execution.events,
            error,
            Vec::new(),
        )
    }
}

impl DomArgs {
    async fn run(self) -> Result<()> {
        let timeout = validate_command_timeout(self.timeout)?;
        if self.accessibility && self.html {
            bail!("--accessibility and --html are mutually exclusive");
        }
        if let Some(output) = self.output.as_ref() {
            ensure_output_can_be_created(output)?;
        }
        let kind = if self.html { "html" } else { "accessibility" };
        let wait = packaged_wait_for(self.wait_for.as_deref(), timeout)?;
        let selector = option_js_string(self.selector.as_deref())?;
        let script = format!(
            r#"
{goto}
{wait}
const value = await browser.dom({{ html: {html}, accessibility: {accessibility}, selector: {selector} }});
return {{
  kind: {kind},
  value,
  bytes: Buffer.byteLength(typeof value === "string" ? value : JSON.stringify(value), "utf8")
}};
"#,
            goto = goto_line(self.url.as_deref(), timeout)?,
            wait = wait,
            html = self.html,
            accessibility = !self.html,
            selector = selector,
            kind = js_string(kind)?,
        );
        let mut run = BrowserCommandRun::prepare(CommandRunOptions {
            command: "dom",
            profile: self.profile,
            service: self.service,
            instance: self.instance,
            new_instance: self.new,
            headed: self.headed,
            timeout,
            viewport: self.viewport_size,
            acts_on_current_page: self.url.is_none(),
            exact_name: None,
        })
        .await?;
        let execution = execute_browser_script(&mut run, &script, BrowserScriptOptions::default())
            .await
            .unwrap_or_else(BrowserScriptExecution::from_error);
        let mut payload = execution.result.clone().unwrap_or(Value::Null);
        if let (None, Some(output)) = (execution.error.as_ref(), self.output.as_ref()) {
            write_dom_output(output, &payload)?;
            if let Value::Object(map) = &mut payload {
                map.insert(
                    "path".to_string(),
                    Value::String(output.display().to_string()),
                );
            }
        }
        run.finish(
            self.json,
            with_payload_fields(payload),
            Vec::new(),
            execution.events,
            execution.error,
            Vec::new(),
        )
    }
}

impl EvalArgs {
    async fn run(self) -> Result<()> {
        let timeout = validate_command_timeout(self.timeout)?;
        let wait = packaged_wait_for(self.wait_for.as_deref(), timeout)?;
        let js = eval_expression_script(&self.js)?;
        let script = format!(
            r#"
{goto}
{wait}
const value = await browser.evaluate({js});
return {{ value, kind: "json" }};
"#,
            goto = goto_line(self.url.as_deref(), timeout)?,
            wait = wait,
            js = js,
        );
        let mut run = BrowserCommandRun::prepare(CommandRunOptions {
            command: "eval",
            profile: self.profile,
            service: self.service,
            instance: self.instance,
            new_instance: self.new,
            headed: self.headed,
            timeout,
            viewport: self.viewport_size,
            acts_on_current_page: self.url.is_none(),
            exact_name: None,
        })
        .await?;
        let execution = execute_browser_script(&mut run, &script, BrowserScriptOptions::default())
            .await
            .unwrap_or_else(BrowserScriptExecution::from_error);
        let payload = execution.result.clone().unwrap_or(Value::Null);
        run.finish(
            self.json,
            with_payload_fields(payload),
            Vec::new(),
            execution.events,
            execution.error,
            Vec::new(),
        )
    }
}

impl NetworkArgs {
    async fn run(self) -> Result<()> {
        let timeout = validate_command_timeout(self.timeout)?;
        if self.duration > MAX_NETWORK_DURATION_SECS {
            bail!("--duration must be <= {MAX_NETWORK_DURATION_SECS} seconds");
        }
        if let Some(output) = self.output.as_ref() {
            ensure_output_can_be_created(output)?;
        }
        let filter = option_js_string(self.filter.as_deref())?;
        let script = format!(
            r#"
browser.clearNetwork();
{goto}
if ({duration_ms} > 0) {{
  await new Promise(resolve => setTimeout(resolve, {duration_ms}));
}}
const matcher = {filter} === null ? null : new RegExp({filter});
const entries = (await browser.network()).filter(entry => !matcher || matcher.test(entry.url));
return {{ entries, duration_ms: {duration_ms}, truncated: false }};
"#,
            goto = goto_line(self.url.as_deref(), timeout)?,
            duration_ms = self.duration * 1000,
            filter = filter,
        );
        let mut run = BrowserCommandRun::prepare(CommandRunOptions {
            command: "network",
            profile: self.profile,
            service: self.service,
            instance: self.instance,
            new_instance: self.new,
            headed: self.headed,
            timeout,
            viewport: self.viewport_size,
            acts_on_current_page: self.url.is_none(),
            exact_name: None,
        })
        .await?;
        let execution = execute_browser_script(
            &mut run,
            &script,
            BrowserScriptOptions {
                include_body: self.include_body,
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(BrowserScriptExecution::from_error);
        let payload = execution.result.clone().unwrap_or(Value::Null);
        if let (None, Some(output)) = (execution.error.as_ref(), self.output.as_ref()) {
            fs::write(output, serde_json::to_vec_pretty(&payload)?)
                .with_context(|| format!("writing {}", output.display()))?;
        }
        run.finish(
            self.json,
            with_payload_fields(payload),
            Vec::new(),
            execution.events,
            execution.error,
            Vec::new(),
        )
    }
}

impl HostArgs {
    async fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Browser)?;
        let lock_path = self.profile_root.join(PROFILE_LOCK_FILE);
        wait_for_registration(&registry, &self.id, browser_registration_timeout()?).await?;

        if self.durable {
            let result = self.run_durable().await;
            remove_lock_if_matches(&lock_path, &self.id);
            return result;
        }

        loop {
            sleep(Duration::from_millis(250)).await;
            let entity = match registry.get(&self.id)? {
                Some(entity) => entity,
                None => break,
            };

            // A script waiting on a person (`ah.requestHumanAttention`)
            // pauses the reaper for as long as it waits.
            if self.idle_timeout > 0 && !registry.idle_paused(&self.id).unwrap_or(false) {
                let idle_for = Utc::now()
                    .signed_duration_since(entity.last_active_at)
                    .to_std()
                    .unwrap_or_default();
                if idle_for >= Duration::from_secs(self.idle_timeout) {
                    let _ = registry.remove(&self.id);
                    remove_lock_if_matches(&lock_path, &self.id);
                    break;
                }
            }
        }

        remove_lock_if_matches(&lock_path, &self.id);
        Ok(())
    }
}

impl HostArgs {
    /// Serve the instance from a durable Electron host until it is killed,
    /// reaped or Electron exits (`browser_host`).
    async fn run_durable(&self) -> Result<()> {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        // `instance kill` sends SIGTERM: stop serving and shut Electron down
        // instead of dying with it still open. (A host killed outright still
        // takes Electron with it: the automation host exits when its stdin
        // closes.)
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            signal_hook::flag::register(signal, Arc::clone(&stop))
                .context("installing the browser host's signal handlers")?;
        }
        let site_policy = match agent_browser_profiles::load_profile(&self.profile_root)
            .with_context(|| format!("loading browser profile {}", self.profile_root.display()))
            .and_then(|profile| profile_site_policy(&profile))
        {
            Ok(policy) => policy,
            Err(err) => {
                // `instance new` is waiting for the host's state: tell it why.
                crate::browser_host::publish_failure(&self.id, &err);
                return Err(err);
            }
        };
        let viewport = self.viewport_size.unwrap_or_default();
        let config = crate::browser_host::DurableHostConfig {
            id: self.id.clone(),
            profile_root: self.profile_root.clone(),
            headed: self.headed,
            width: viewport.width,
            height: viewport.height,
            idle_timeout: Duration::from_secs(self.idle_timeout),
            site_modes: (!site_policy.is_unrestricted()).then(|| site_policy.to_wire_json()),
        };
        tokio::task::spawn_blocking(move || crate::browser_host::run_durable_host(config, stop))
            .await
            .context("browser host task panicked")?
    }
}

struct CommandRunOptions {
    command: &'static str,
    profile: Option<String>,
    service: Option<String>,
    instance: Option<String>,
    new_instance: bool,
    headed: bool,
    timeout: Duration,
    /// `None`: the command did not pass `--viewport-size`.
    viewport: Option<BrowserViewport>,
    /// The command has no `--url`: it acts on the current page, which only a
    /// durable instance has.
    acts_on_current_page: bool,
    /// The daemon's browser host for a session (`internal-run`): the
    /// instance is the one named this, found by that exact name or created
    /// with it; the default resolution (ancestor walk, environment, the
    /// profile's unique alive instance) is never used, so one session's run
    /// never lands on another session's instance.
    exact_name: Option<String>,
}

/// Where a command's script runs.
enum RunTarget {
    /// On this machine: a per-command Electron, or the durable host of the
    /// instance (outside an agent session, and in the daemon's own host).
    Local(Box<LocalTarget>),
    /// Inside an agent session: in the daemon's browser host, outside the
    /// session's sandbox (`crate::browser_session`).
    Daemon(Box<crate::browser_session::DaemonTarget>),
}

#[derive(Clone)]
struct LocalTarget {
    profile: agent_browser_profiles::DiscoveredProfile,
    /// The profile's per-site modes, enforced by the Electron host.
    site_policy: agent_browser_profiles::SitePolicy,
    instance: Entity,
    /// The instance's durable host, when one serves it: commands run on its
    /// open page instead of starting their own Electron.
    host: Option<crate::browser_host::HostEndpoint>,
}

pub(crate) struct BrowserCommandRun {
    command: &'static str,
    /// The profile's name and the instance's id, for the envelope (a
    /// daemon-hosted run learns the instance's id from the daemon).
    profile_name: String,
    pub(crate) instance_id: String,
    service: Option<String>,
    pub(crate) instance_created: bool,
    target: RunTarget,
    /// Show the window of a per-command Electron (the instance was created
    /// headed, or this command asked for it).
    headed: bool,
    pub(crate) timeout: Duration,
    viewport: BrowserViewport,
    pub(crate) warnings: Vec<String>,
    started_at: chrono::DateTime<Utc>,
    started_instant: Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct BrowserScriptOptions {
    pub(crate) include_body: bool,
    memory_cap_bytes: u64,
    /// Refuse `browser.setInputFiles` (`fileInputs: "refused"` to the host):
    /// set for a run of the daemon's browser host, outside the session's
    /// sandbox, where a path the script names would be read with the
    /// daemon's rights, not the session's ([`daemon_hosted_run`]).
    pub(crate) refuse_file_inputs: bool,
    /// `ah browser real-sites sign-in` only: the site whose `read-only`
    /// mode the Electron host lifts to `agent` for the requests of this
    /// run's page while its handoff waits on the person (`personSignIn` to
    /// the host; Browser-Command.md § The real-site suite, Consoles).
    /// Private to this module: the one place that sets it is
    /// [`run_person_sign_in`], which sends it only to an Electron host it
    /// launched itself, over that host's stdio link. No flag, environment
    /// variable or session request reaches it, and the durable instance
    /// host refuses it (`browser_host`).
    person_sign_in_site: Option<String>,
    /// `ah browser real-sites sign-in` only: its registration with the
    /// running local daemon, so the daemon serves its handoff's view to the
    /// person (`crate::browser_handoff::TerminalViewHost`). Set only by
    /// [`run_person_sign_in`].
    terminal_view_host: Option<std::sync::Arc<crate::browser_handoff::TerminalViewHost>>,
    /// A site pack's run (`run-script --pack`): its scope (`name`,
    /// `domains`, `defaultMode`), sent to the Electron host as
    /// `options.sitePack`, which confines the run to the pack's domains.
    /// Set only after the pack passed the trust gate
    /// (`crate::browser_site_pack::gate`).
    pub(crate) site_pack: Option<Value>,
    /// With [`Self::site_pack`]: `run-script --pack-after`'s script, sent as
    /// `options.sitePackAfter`, which the host runs on the page the pack's
    /// script leaves, before the run's end clears it.
    pub(crate) site_pack_after: Option<String>,
    /// Inside an agent session: the pack and script a `run-script --pack`
    /// names, for the daemon's browser host, which runs the gate on its own
    /// store and sends the script itself (`crate::browser_session`).
    pub(crate) session_site_pack: Option<ah_rest_server::browser_hosts::BrowserRunSitePack>,
}

/// The environment variable the daemon sets for the `ah browser` helpers it
/// runs for agent sessions (`crate::browser_session::DaemonBrowserHosts`).
/// Such a run refuses `browser.setInputFiles`, never creates a profile that
/// does not exist, and attributes its handoffs to the session (`AH_SESSION_ID`).
pub(crate) const DAEMON_HOSTED_ENV: &str = "AH_BROWSER_DAEMON_HOSTED";

/// Whether this process is an `ah browser` helper of the daemon's browser
/// host ([`DAEMON_HOSTED_ENV`]).
pub(crate) fn daemon_hosted_run() -> bool {
    std::env::var(DAEMON_HOSTED_ENV).is_ok_and(|value| value == "1")
}

/// The `options` of a `sessionEvalScript` call (the Electron host's
/// `automation-rpc.ts`).
fn script_options_json(timeout: Duration, options: &BrowserScriptOptions) -> Value {
    let mut value = json!({
        "timeoutMs": timeout.as_millis() as u64,
        "includeBody": options.include_body,
        "memoryCapBytes": options.memory_cap_bytes,
    });
    if options.refuse_file_inputs {
        value["fileInputs"] = json!("refused");
    }
    if let Some(site) = options.person_sign_in_site.as_deref() {
        value[PERSON_SIGN_IN_OPTION] = json!({ "site": site });
    }
    if let Some(scope) = &options.site_pack {
        value[SITE_PACK_OPTION] = scope.clone();
        if let Some(after) = &options.site_pack_after {
            value[SITE_PACK_AFTER_OPTION] = json!(after);
        }
    }
    value
}

/// The `sessionEvalScript` option carrying [`BrowserScriptOptions::site_pack_after`].
pub(crate) const SITE_PACK_AFTER_OPTION: &str = "sitePackAfter";

/// The `sessionEvalScript` option of a site pack's run
/// ([`BrowserScriptOptions::site_pack`]).
pub(crate) const SITE_PACK_OPTION: &str = "sitePack";

/// The `sessionEvalScript` option of a sign-in run
/// ([`BrowserScriptOptions::person_sign_in_site`]).
pub(crate) const PERSON_SIGN_IN_OPTION: &str = "personSignIn";

/// Run the script of `ah browser real-sites sign-in` on `profile`: a fresh
/// instance of the profile, served by an Electron host this process starts
/// for the run alone (never a durable instance's host, which other
/// commands reach), with the run told that `site`'s `read-only` mode turns
/// to `agent` while its `ah.requestHumanAttention` waits on the person
/// (Browser-Command.md § The real-site suite, Consoles).
///
/// Nothing is written to the profile: the widening exists only in that
/// Electron host's memory, for that page, during the handoff. Every other
/// `ah browser` command on the profile, at any moment, reads and is held to
/// the configured modes, and a sign-in that dies leaves nothing widened.
/// The run's instance is removed when the run ends.
pub(crate) async fn run_person_sign_in(
    profile: &str,
    site: &str,
    script: &str,
    timeout: Duration,
) -> Result<BrowserScriptExecution> {
    if crate::browser_session::SessionBrowserClient::from_env()?.is_some() {
        bail!("a sign-in does not run inside an agent session");
    }
    let registry = Registry::open(EntityKind::Browser)?;
    if let Some(existing) = alive_for_profile(&registry, profile)? {
        bail!(
            "browser profile '{profile}' already has an alive instance ({}); kill it \
             (`ah browser instance kill {}`) before signing in",
            display_entity_name(&existing),
            existing.id
        );
    }
    let instance = create_instance(CreateInstanceOptions {
        profile: profile.to_string(),
        name: None,
        idle_timeout: Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS),
        headed: false,
        durable: false,
        viewport: BrowserViewport::default(),
    })
    .await?;
    let outcome = async {
        let run = BrowserCommandRun::prepare(CommandRunOptions {
            command: "run-script",
            profile: Some(profile.to_string()),
            service: None,
            instance: Some(instance.id.clone()),
            new_instance: false,
            headed: false,
            timeout,
            viewport: None,
            acts_on_current_page: false,
            exact_name: None,
        })
        .await?;
        let local = match &run.target {
            RunTarget::Local(local) if local.host.is_none() && local.instance.id == instance.id => {
                (**local).clone()
            }
            _ => bail!("the sign-in runs only in a browser this command starts itself"),
        };
        // The running daemon serves the handoff's view to the person (the
        // inbox's Open) only for a request it can attest; without one the
        // person reaches the view at its loopback address only.
        let terminal_view_host = match crate::browser_handoff::TerminalViewHost::register().await {
            Ok(host) => host.map(std::sync::Arc::new),
            Err(error) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "ah browser: the daemon cannot serve this sign-in's view ({error:#}); \
                     open it at the remote view's address printed below"
                );
                None
            }
        };
        let options = BrowserScriptOptions {
            person_sign_in_site: Some(site.to_string()),
            terminal_view_host: terminal_view_host.clone(),
            ..Default::default()
        };
        let execution = execute_browser_script_electron(&run, &local, script, options).await;
        if let Some(host) = terminal_view_host {
            host.unregister().await;
        }
        execution
    }
    .await;
    if let Err(error) = kill_one(&registry, &instance.id) {
        tracing::warn!(instance = %instance.id, %error, "could not remove the sign-in's instance");
    }
    outcome
}

#[derive(Debug, Clone)]
struct ElectronBrowserScriptRequest {
    profile_name: String,
    profile_path: PathBuf,
    /// Normalized site modes for the host to enforce; `None` when the
    /// profile restricts no site.
    site_modes: Option<Value>,
    script: String,
    timeout: Duration,
    viewport: BrowserViewport,
    /// Show the window (`--headed`) instead of rendering offscreen.
    headed: bool,
    options: BrowserScriptOptions,
    /// Answers the script's `ah.requestHumanAttention` calls; `None` when
    /// handoffs cannot be raised (the script's call then fails at once).
    handoffs: Option<std::sync::Arc<crate::browser_handoff::HandoffBroker>>,
}

impl Default for BrowserScriptOptions {
    fn default() -> Self {
        Self {
            include_body: false,
            memory_cap_bytes: std::env::var("AH_BROWSER_MEMORY_CAP_BYTES")
                .ok()
                .and_then(|raw| raw.parse().ok())
                .unwrap_or(256 * 1024 * 1024),
            refuse_file_inputs: daemon_hosted_run(),
            person_sign_in_site: None,
            terminal_view_host: None,
            site_pack: None,
            site_pack_after: None,
            session_site_pack: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct BrowserRpcArtifact {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) mime: String,
    pub(crate) bytes: u64,
    #[serde(default, skip_serializing)]
    pub(crate) body_base64: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct BrowserScriptError {
    pub(crate) code: String,
    pub(crate) message: String,
    /// For `SITE_MODE_REFUSED`: the refused request (`url`, `method`) and the
    /// mode and rule that refused it (`mode`, `site`, `host`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refusal: Option<Value>,
}

#[derive(Debug, Clone)]
pub(crate) struct BrowserScriptExecution {
    pub(crate) result: Option<Value>,
    pub(crate) artifacts: Vec<BrowserRpcArtifact>,
    pub(crate) events: Vec<Value>,
    pub(crate) error: Option<BrowserScriptError>,
}

#[derive(Debug, Deserialize)]
struct LocalRuntimeResponse {
    ok: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    artifacts: Vec<BrowserRpcArtifact>,
    #[serde(default)]
    events: Vec<Value>,
    #[serde(default)]
    error: Option<BrowserScriptError>,
}

impl BrowserCommandRun {
    async fn prepare(options: CommandRunOptions) -> Result<Self> {
        // Inside an agent session the script runs in the daemon's browser
        // host: nothing here touches the instance registry, the profile or
        // Electron, which the session's sandbox may hide or refuse
        // (`crate::browser_session`).
        if options.exact_name.is_none() {
            if let Some(client) = crate::browser_session::SessionBrowserClient::from_env()? {
                return Self::prepare_in_session(options, client);
            }
        }
        let registry = Registry::open(EntityKind::Browser)?;
        let profile_seed =
            resolve_profile_seed(options.profile.as_deref(), options.service.as_deref())?;
        let viewport = options.viewport.unwrap_or_default();
        let existing = match options.exact_name.as_deref() {
            Some(name) => registry.get(name)?,
            None if options.new_instance => None,
            None => resolve_target_instance(
                &registry,
                options.instance.as_deref(),
                Some(&profile_seed),
            )?,
        };
        if let (Some(entity), Some(_)) = (existing.as_ref(), options.exact_name.as_deref()) {
            if entity.profile != profile_seed {
                bail!(
                    "browser instance {} is bound to profile {}, not {profile_seed}",
                    entity.id,
                    entity.profile
                );
            }
        }
        let (instance, instance_created) = if options.new_instance && existing.is_none() {
            let entity = create_instance(CreateInstanceOptions {
                profile: profile_seed.clone(),
                name: options.exact_name.clone(),
                idle_timeout: Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS),
                headed: options.headed,
                durable: true,
                viewport,
            })
            .await?;
            eprintln!("Created browser instance: {}", entity.id);
            (entity, true)
        } else {
            match existing {
                Some(entity) => (entity, false),
                None => {
                    if options.acts_on_current_page {
                        bail!(no_current_page_message(None));
                    }
                    // Implicit auto-creation keeps the per-command Electron:
                    // a one-off command should not leave a browser running.
                    let entity = create_instance(CreateInstanceOptions {
                        profile: profile_seed.clone(),
                        name: options.exact_name.clone(),
                        idle_timeout: Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS),
                        headed: options.headed,
                        durable: false,
                        viewport,
                    })
                    .await?;
                    (entity, true)
                }
            }
        };

        let (durable, instance_headed) =
            crate::browser_host::endpoint_mode(instance.rpc_endpoint.as_deref());
        if options.headed && !instance_created && !instance_headed {
            bail!(
                "browser instance {} was started without --headed; whether its window is shown \
                 is decided when it starts. Kill it (`ah browser instance kill {}`) and create it \
                 again with `ah browser instance new --headed`",
                display_entity_name(&instance),
                display_entity_name(&instance)
            );
        }
        let mut warnings = Vec::new();
        let host = if durable && !script_backend_is_node_runtime() {
            match crate::browser_host::read_host_state(&instance.id)? {
                Some(file) => match file.state {
                    crate::browser_host::HostState::Ready(endpoint) => {
                        if options.viewport.is_some_and(|requested| {
                            requested.width != endpoint.width || requested.height != endpoint.height
                        }) {
                            warnings.push(format!(
                                "--viewport-size is ignored: instance {} keeps the {}x{} viewport \
                                 it was created with",
                                instance.id, endpoint.width, endpoint.height
                            ));
                        }
                        Some(endpoint)
                    }
                    crate::browser_host::HostState::PerCommand { .. } => None,
                    crate::browser_host::HostState::Failed { message } => {
                        bail!(
                            "browser instance {} failed to start: {message}",
                            instance.id
                        )
                    }
                },
                None => bail!(
                    "browser instance {} has no running Electron host; kill it and create a \
                     new one",
                    instance.id
                ),
            }
        } else {
            None
        };

        if options.acts_on_current_page && host.is_none() && !script_backend_is_node_runtime() {
            bail!(no_current_page_message(Some(&instance)));
        }

        let _ = registry.touch(&instance.id);
        let profile_dir = agent_browser_profiles::resolve_profile_dir(Some(&instance.profile))
            .with_context(|| format!("resolving browser profile '{}'", instance.profile))?;
        let profile = validate_profile(&instance.profile, &profile_dir)?;
        let site_policy = profile_site_policy(&profile)?;

        Ok(Self {
            command: options.command,
            profile_name: profile.name.clone(),
            instance_id: instance.id.clone(),
            service: options.service,
            instance_created,
            target: RunTarget::Local(Box::new(LocalTarget {
                profile,
                site_policy,
                instance,
                host,
            })),
            headed: options.headed || instance_headed,
            timeout: options.timeout,
            viewport,
            warnings,
            started_at: Utc::now(),
            started_instant: Instant::now(),
        })
    }

    /// The run of a command inside an agent session: the daemon's browser
    /// host runs the script on the session's instance of the profile
    /// (`crate::browser_session`). The profile must be named (`--profile`):
    /// `--service` discovery reads the profiles directory, which is the
    /// daemon's, and a session drives only the profiles it is granted.
    fn prepare_in_session(
        options: CommandRunOptions,
        client: crate::browser_session::SessionBrowserClient,
    ) -> Result<Self> {
        if options.instance.is_some() {
            bail!(
                "inside an agent session a browser instance is named by its profile \
                 (--profile): the daemon keeps one instance of each profile for the session"
            );
        }
        let profile = match options.profile.as_deref() {
            Some(profile) => agent_browser_profiles::resolve_profile_name(Some(profile))?,
            None => bail!(
                "inside an agent session pass --profile: the daemon runs the browser, and a \
                 session drives only the profiles it is granted (browser-profile:<name>)"
            ),
        };
        Ok(Self {
            command: options.command,
            profile_name: profile.clone(),
            instance_id: String::new(),
            service: options.service,
            instance_created: false,
            target: RunTarget::Daemon(Box::new(crate::browser_session::DaemonTarget {
                client,
                profile,
                keep: options.new_instance,
                headed: options.headed,
                viewport: options.viewport,
                acts_on_current_page: options.acts_on_current_page,
            })),
            headed: options.headed,
            timeout: options.timeout,
            viewport: options.viewport.unwrap_or_default(),
            warnings: Vec::new(),
            started_at: Utc::now(),
            started_instant: Instant::now(),
        })
    }

    fn finish(
        &mut self,
        json_output: bool,
        result: Value,
        artifacts: Vec<BrowserRpcArtifact>,
        events: Vec<Value>,
        error: Option<BrowserScriptError>,
        warnings: Vec<String>,
    ) -> Result<()> {
        let finished_at = Utc::now();
        let wall_ms = self.started_instant.elapsed().as_millis() as u64;
        if !json_output {
            for warning in &self.warnings {
                eprintln!("Warning: {warning}");
            }
        }
        let mut warnings = warnings;
        warnings.splice(0..0, self.warnings.drain(..));
        let (status, exit_code) = match error.as_ref().map(|err| err.code.as_str()) {
            None => ("ok", 0),
            Some("TIMEOUT") => ("error", EXIT_TIMEOUT),
            Some(_) => ("error", 1),
        };
        let envelope = json!({
            "command": self.command,
            "profile": self.profile_name,
            "service": self.service,
            "instance_id": self.instance_id,
            "instance_created": self.instance_created,
            "status": status,
            "exit_code": exit_code,
            "started_at": self.started_at.to_rfc3339(),
            "finished_at": finished_at.to_rfc3339(),
            "wall_ms": wall_ms,
            "timing": {
                "started_at": self.started_at.to_rfc3339(),
                "finished_at": finished_at.to_rfc3339(),
                "wall_ms": wall_ms,
            },
            "result": result,
            "artifacts": artifacts,
            "events": events,
            "warnings": warnings,
            "error": error,
        });

        if json_output {
            write_browser_stdout_line(&serde_json::to_string_pretty(&envelope)?)?;
        } else if exit_code == 0 {
            print_human_browser_result(self.command, &envelope)?;
        } else if let Some(error) = envelope.get("error") {
            eprintln!("{}", serde_json::to_string_pretty(error)?);
        }

        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        Ok(())
    }
}

/// Why a command without `--url` cannot run: only a durable instance keeps a
/// page between commands.
fn no_current_page_message(instance: Option<&Entity>) -> String {
    let target = match instance {
        Some(entity) => format!(
            "browser instance {} has no page kept open between commands (it was created \
             implicitly, or by an older `ah`)",
            display_entity_name(entity)
        ),
        None => "no browser instance with an open page was found".to_string(),
    };
    format!(
        "{target}. Pass --url, or create one with `ah browser instance new --profile NAME` and \
         target it with --instance"
    )
}

impl BrowserScriptExecution {
    fn from_error(error: anyhow::Error) -> Self {
        Self {
            result: None,
            artifacts: Vec::new(),
            events: Vec::new(),
            error: Some(BrowserScriptError {
                code: "INTERNAL".to_string(),
                // The whole chain: the context alone ("finding Electron
                // automation host") would hide what is missing (BPP-M2p).
                message: format!("{error:#}"),
                refusal: None,
            }),
        }
    }

    fn timeout(timeout: Duration) -> Self {
        Self {
            result: None,
            artifacts: Vec::new(),
            events: Vec::new(),
            error: Some(BrowserScriptError {
                code: "TIMEOUT".to_string(),
                message: format!(
                    "browser script exceeded {} timeout",
                    format_duration(timeout)
                ),
                refusal: None,
            }),
        }
    }
}

/// The local and Playwright test backends do not enforce per-site modes
/// (only the Electron host does), so they refuse a profile that sets any
/// restriction instead of running unrestricted.
fn site_modes_unenforced_execution(backend: &str, profile: &str) -> BrowserScriptExecution {
    BrowserScriptExecution {
        result: None,
        artifacts: Vec::new(),
        events: Vec::new(),
        error: Some(BrowserScriptError {
            code: "PROFILE_NOT_READY".to_string(),
            message: format!(
                "browser profile '{profile}' restricts sites ({}), which only the Electron \
                 automation host enforces; the {backend} script backend cannot run it",
                agent_browser_profiles::SITE_MODES_KEY
            ),
            refusal: None,
        }),
    }
}

/// The local and Playwright test backends cannot confine a site pack's run
/// to its declared domains (only the Electron host does), so they refuse it.
fn site_pack_unenforced_execution(backend: &str) -> BrowserScriptExecution {
    BrowserScriptExecution {
        result: None,
        artifacts: Vec::new(),
        events: Vec::new(),
        error: Some(BrowserScriptError {
            code: "SITE_MODE_REFUSED".to_string(),
            message: format!(
                "a site pack's run is confined to its declared domains, which only the Electron \
                 automation host enforces; the {backend} script backend cannot run it"
            ),
            refusal: Some(json!({ "reason": "engine-cannot-enforce" })),
        }),
    }
}

fn electron_ready_timeout_execution(
    error: &anyhow::Error,
    timeout: Duration,
) -> Option<BrowserScriptExecution> {
    error
        .chain()
        .any(|cause| {
            cause.to_string().contains(crate::cloud_coding::ELECTRON_READY_TIMEOUT_MESSAGE)
        })
        .then(|| BrowserScriptExecution::timeout(timeout))
}

fn format_duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis.is_multiple_of(1000) {
        format!("{}s", duration.as_secs())
    } else {
        format!("{millis}ms")
    }
}

async fn execute_browser_script(
    run: &mut BrowserCommandRun,
    script: &str,
    options: BrowserScriptOptions,
) -> Result<BrowserScriptExecution> {
    let local = match &run.target {
        RunTarget::Daemon(daemon) => {
            let daemon = daemon.clone();
            return crate::browser_session::execute_in_daemon(run, &daemon, script, &options).await;
        }
        RunTarget::Local(local) => (**local).clone(),
    };
    let backend = std::env::var("AH_BROWSER_SCRIPT_BACKEND").ok();
    if let (Some(endpoint), false) = (local.host.clone(), script_backend_is_node_runtime()) {
        return execute_browser_script_via_host(run, &local, &endpoint, script, options).await;
    }
    if let Some(label @ ("local" | "playwright")) = backend.as_deref() {
        if options.site_pack.is_some() {
            return Ok(site_pack_unenforced_execution(label));
        }
        if !local.site_policy.is_unrestricted() {
            return Ok(site_modes_unenforced_execution(label, &local.profile.name));
        }
    }
    match backend.as_deref() {
        Some("local") => {
            return execute_browser_script_node_runtime(
                "local",
                LOCAL_SCRIPT_RUNTIME,
                run,
                &local,
                script,
                options,
            );
        }
        Some("playwright") => {
            return execute_browser_script_node_runtime(
                "playwright",
                PLAYWRIGHT_SCRIPT_RUNTIME,
                run,
                &local,
                script,
                options,
            );
        }
        _ => {}
    }
    execute_browser_script_electron(run, &local, script, options).await
}

fn execute_browser_script_node_runtime(
    label: &str,
    runtime_source: &str,
    run: &BrowserCommandRun,
    local: &LocalTarget,
    script: &str,
    options: BrowserScriptOptions,
) -> Result<BrowserScriptExecution> {
    let node = std::env::var("AH_BROWSER_LOCAL_NODE").unwrap_or_else(|_| "node".to_string());
    let mut child = Command::new(&node)
        .arg("-e")
        .arg(runtime_source)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawning {label} browser script runtime via {node}"))?;

    let request = json!({
        "method": "sessionEvalScript",
        "instance_id": local.instance.id,
        "profile": {
            "name": local.profile.name,
            "root": local.profile.path,
        },
        "script": script,
        "options": script_options_json(run.timeout, &options),
        "viewport": {
            "width": run.viewport.width,
            "height": run.viewport.height,
        },
    });
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("{label} browser script runtime stdin unavailable"))?;
        serde_json::to_writer(&mut *stdin, &request)?;
        stdin.flush()?;
    }
    drop(child.stdin.take());

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("{label} browser script runtime stdout unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("{label} browser script runtime stderr unavailable"))?;
    let stdout_reader = std::thread::spawn(move || -> Result<String> {
        let mut stdout = stdout;
        let mut body = String::new();
        stdout.read_to_string(&mut body)?;
        Ok(body)
    });
    let stderr_reader = std::thread::spawn(move || -> Result<String> {
        let mut stderr = stderr;
        let mut body = String::new();
        stderr.read_to_string(&mut body)?;
        Ok(body)
    });

    let child_pid = child.id();
    let status = match child.wait_timeout(run.timeout)? {
        Some(status) => status,
        None => {
            terminate_script_runtime_tree(child_pid);
            let _ = child.kill();
            let _ = child.wait();
            return Ok(BrowserScriptExecution::timeout(run.timeout));
        }
    };

    // node.exe exited but on Windows any grandchild it spawned
    // (Playwright's chrome.exe) survives and holds the inherited pipe
    // handles open — `read_to_string` on our stdout/stderr readers then
    // blocks forever and `ah browser run-script` never returns.
    // Kill the tree so those grandchildren exit and the pipes close.
    // Unix already gets the right cleanup via the process-group signal
    // path, so this call is a no-op there.
    terminate_script_runtime_tree(child_pid);

    let stdout = stdout_reader
        .join()
        .map_err(|_| anyhow!("{label} browser script stdout reader panicked"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow!("{label} browser script stderr reader panicked"))??;
    if !status.success() && stdout.trim().is_empty() {
        bail!("{label} browser script runtime exited with {status}: {stderr}");
    }
    let response: LocalRuntimeResponse = serde_json::from_str(stdout.trim())
        .with_context(|| format!("parsing {label} browser runtime response: {stdout}"))?;
    Ok(BrowserScriptExecution {
        result: response.result,
        artifacts: response.artifacts,
        events: response.events,
        error: if response.ok { None } else { response.error },
    })
}

/// Run the script on a durable instance's open page, through its host
/// (`browser_host`). The host's warnings (a window it had to reopen) join
/// the command's.
async fn execute_browser_script_via_host(
    run: &mut BrowserCommandRun,
    local: &LocalTarget,
    endpoint: &crate::browser_host::HostEndpoint,
    script: &str,
    options: BrowserScriptOptions,
) -> Result<BrowserScriptExecution> {
    // This process answers the script's `ah.requestHumanAttention`, as in a
    // per-command run; the host only forwards (`browser_host`, "Handoffs
    // through the host").
    let handoffs = handoff_broker_for(local, false, None);
    let body =
        crate::browser_host::HostRequestBody::Eval(Box::new(crate::browser_host::EvalRequest {
            script: script.to_string(),
            profile: json!({
                "name": local.profile.name,
                "root": local.profile.path.display().to_string(),
            }),
            options: script_options_json(run.timeout, &options),
            site_modes: (!local.site_policy.is_unrestricted())
                .then(|| local.site_policy.to_wire_json()),
            timeout_ms: run.timeout.as_millis() as u64,
            host_calls: handoffs.is_some(),
        }));
    let endpoint = endpoint.clone();
    let wait = crate::browser_host::eval_wait(run.timeout);
    let broker = handoffs.clone();
    let response = tokio::task::spawn_blocking(move || match broker.as_deref() {
        Some(broker) => crate::browser_host::call_host_forwarding(&endpoint, body, wait, broker),
        None => crate::browser_host::call_host(&endpoint, body, wait),
    })
    .await
    .context("browser host client task panicked")?
    .with_context(|| format!("reaching browser instance {}", local.instance.id));
    let mut execution = match response {
        Ok(Some(response)) => execution_from_host_response(run, response),
        Ok(None) => Ok(BrowserScriptExecution::timeout(run.timeout)),
        Err(err) => Err(err),
    };
    finalize_handoffs(handoffs, &mut execution);
    execution
}

/// A durable host's answer to an `eval` as an execution; the host's warnings
/// (a window it had to reopen) join the command's.
fn execution_from_host_response(
    run: &mut BrowserCommandRun,
    response: crate::browser_host::HostResponse,
) -> Result<BrowserScriptExecution> {
    run.warnings.extend(response.warnings);
    if !response.ok {
        let error = response.error.unwrap_or(crate::browser_host::HostError {
            code: "INTERNAL".to_string(),
            message: "the browser instance host returned an error without details".to_string(),
        });
        return Ok(BrowserScriptExecution {
            result: None,
            artifacts: Vec::new(),
            events: Vec::new(),
            error: Some(BrowserScriptError {
                code: error.code,
                message: error.message,
                refusal: None,
            }),
        });
    }
    execution_from_session_eval_value(response.value.unwrap_or(Value::Null))
}

/// A `sessionEvalScript` result (`{ result, artifacts, events, error }`) as
/// an execution.
fn execution_from_session_eval_value(value: Value) -> Result<BrowserScriptExecution> {
    Ok(BrowserScriptExecution {
        result: value.get("result").cloned(),
        artifacts: serde_json::from_value(
            value.get("artifacts").cloned().unwrap_or(Value::Array(Vec::new())),
        )?,
        events: value.get("events").and_then(Value::as_array).cloned().unwrap_or_default(),
        error: value.get("error").cloned().map(serde_json::from_value).transpose()?,
    })
}

/// The broker that answers a run's `ah.requestHumanAttention` calls, or
/// `None` when handoffs cannot be raised (the script's call then fails at
/// once with `HANDOFF_UNAVAILABLE`).
///
/// `announce` prints each raised request to stderr
/// (`HandoffContext::announce_to_terminal`), and `terminal_host` attests
/// them for the daemon (`HandoffContext::terminal_host`): a sign-in run's
/// only.
fn handoff_broker_for(
    local: &LocalTarget,
    announce: bool,
    terminal_host: Option<std::sync::Arc<crate::browser_handoff::TerminalViewHost>>,
) -> Option<std::sync::Arc<crate::browser_handoff::HandoffBroker>> {
    match crate::browser_handoff::HandoffContext::from_env(&local.instance.id, &local.profile.name)
    {
        Ok(context) => {
            let context = context
                .with_site_policy(local.site_policy.clone())
                .with_terminal_host(terminal_host);
            let context = if announce {
                context.announcing_to_the_terminal()
            } else {
                context
            };
            Some(std::sync::Arc::new(
                crate::browser_handoff::HandoffBroker::new(context),
            ))
        }
        Err(error) => {
            tracing::warn!(%error, "browser handoffs are unavailable for this run");
            None
        }
    }
}

/// Withdraw what the person never finished and record each handoff's
/// outcome, whatever way the run ended (also on a timeout, when a worker
/// thread may still be unwinding), and add the records to the run's events.
/// On a thread of its own: the broker blocks on its runtime, which must not
/// happen on a runtime thread.
fn finalize_handoffs(
    handoffs: Option<std::sync::Arc<crate::browser_handoff::HandoffBroker>>,
    execution: &mut Result<BrowserScriptExecution>,
) {
    let Some(broker) = handoffs else { return };
    let run_succeeded = matches!(&*execution, Ok(e) if e.error.is_none());
    let records = std::thread::spawn(move || broker.finalize(run_succeeded))
        .join()
        .unwrap_or_default();
    if let Ok(execution) = execution.as_mut() {
        execution.events.extend(records.iter().map(|record| {
            let mut event = record.to_json();
            event["type"] = json!("handoff");
            event
        }));
    }
}

async fn execute_browser_script_electron(
    run: &BrowserCommandRun,
    local: &LocalTarget,
    script: &str,
    options: BrowserScriptOptions,
) -> Result<BrowserScriptExecution> {
    let handoffs = handoff_broker_for(
        local,
        options.person_sign_in_site.is_some(),
        options.terminal_view_host.clone(),
    );
    let request = ElectronBrowserScriptRequest {
        profile_name: local.profile.name.clone(),
        profile_path: local.profile.path.clone(),
        site_modes: (!local.site_policy.is_unrestricted())
            .then(|| local.site_policy.to_wire_json()),
        script: script.to_string(),
        timeout: run.timeout,
        viewport: run.viewport,
        headed: run.headed,
        options,
        handoffs: handoffs.clone(),
    };
    let mut execution = execute_browser_script_electron_with_timeout(request);
    finalize_handoffs(handoffs, &mut execution);
    execution
}

fn execute_browser_script_electron_with_timeout(
    request: ElectronBrowserScriptRequest,
) -> Result<BrowserScriptExecution> {
    let timeout = request.timeout;
    let (result_tx, result_rx) = mpsc::channel();
    let (pid_tx, pid_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("ah-browser-electron-script".to_string())
        .spawn(move || {
            let result = execute_browser_script_electron_blocking(request, pid_tx);
            let _ = result_tx.send(result);
        })
        .context("spawning Electron browser script worker")?;

    receive_electron_browser_worker_result(result_rx, pid_rx, timeout)
}

fn receive_electron_browser_worker_result(
    result_rx: mpsc::Receiver<Result<BrowserScriptExecution>>,
    pid_rx: mpsc::Receiver<u32>,
    timeout: Duration,
) -> Result<BrowserScriptExecution> {
    match result_rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            receive_timed_out_electron_browser_worker(result_rx, pid_rx, timeout)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(anyhow!(
            "Electron browser script worker exited before returning a result"
        )),
    }
}

fn receive_timed_out_electron_browser_worker(
    result_rx: mpsc::Receiver<Result<BrowserScriptExecution>>,
    pid_rx: mpsc::Receiver<u32>,
    timeout: Duration,
) -> Result<BrowserScriptExecution> {
    let pid = match pid_rx.try_recv() {
        Ok(pid) => Some(pid),
        Err(mpsc::TryRecvError::Empty) => match pid_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(pid) => Some(pid),
            Err(err) => {
                tracing::debug!(error = %err, "Electron browser worker timed out before reporting a child pid");
                None
            }
        },
        Err(mpsc::TryRecvError::Disconnected) => None,
    };

    if let Some(pid) = pid {
        match result_rx.recv_timeout(ELECTRON_WORKER_TIMEOUT_GRACE) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => terminate_electron_process_group(pid),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(anyhow!(
                    "Electron browser script worker exited before returning a result"
                ));
            }
        }
    }

    Ok(BrowserScriptExecution::timeout(timeout))
}

fn execute_browser_script_electron_blocking(
    request: ElectronBrowserScriptRequest,
    pid_tx: mpsc::Sender<u32>,
) -> Result<BrowserScriptExecution> {
    let electron_config = ah_core::nodejs_interpreter::find_electron_for_automation()
        .context("finding Electron automation host")?;
    let display_session = crate::display_session::DisplaySession::ensure()
        .context("ensuring display session for Electron")?;
    let mut client = crate::cloud_coding::ElectronRpcClient::spawn(
        &electron_config,
        &request.profile_path,
        &display_session,
    )?;
    let electron_pid = client.process_id();
    let _ = pid_tx.send(electron_pid);
    if let Err(err) = client.wait_for_ready(request.timeout.min(Duration::from_secs(30))) {
        terminate_electron_process_group(electron_pid);
        let _ = client.shutdown();
        if let Some(execution) = electron_ready_timeout_execution(&err, request.timeout) {
            return Ok(execution);
        }
        return Err(err);
    }
    let mut open_options = electron_browser_session_options(
        request.timeout,
        request.viewport,
        request.headed,
        request.site_modes.as_ref(),
    );
    if request.options.person_sign_in_site.is_some() {
        person_sign_in_session_options(&mut open_options);
    }
    let result = client.call_session_eval_script(
        &request.profile_path,
        open_options,
        json!({
            "script": request.script,
            "profile": {
                "name": request.profile_name,
                "root": request.profile_path.display().to_string(),
            },
            "options": script_options_json(request.timeout, &request.options),
        }),
        // The script itself still uses the user-requested timeout above. Keep
        // listening during the worker's existing grace period so Electron can
        // return the typed error produced at that deadline.
        request.timeout + ELECTRON_WORKER_TIMEOUT_GRACE,
        request
            .handoffs
            .as_deref()
            .map(|broker| broker as &dyn crate::cloud_coding::HostCallHandler),
    );
    let shutdown_result = client.shutdown();
    if let Err(err) = shutdown_result {
        tracing::debug!(error = %err, "Electron shutdown after browser script failed");
    }
    execution_from_session_eval_value(result?)
}

/// The Electron host's limit on a `sessionOpen` timeout
/// (`MAX_AUTOMATION_SESSION_TIMEOUT_MS` in `electron-app/src/main/automation-rpc.ts`).
const MAX_SESSION_OPEN_TIMEOUT: Duration = Duration::from_secs(300);

/// The `sessionOpen` options of a sign-in run ([`run_person_sign_in`]),
/// whose script may outlast the host's session limit
/// (`MAX_PERSON_SIGN_IN_TIMEOUT_MS` in `site-modes.ts`): the session's own
/// timeout is held to the host's limit (it is also its default operation
/// timeout), and `keepOpen` keeps the page open past it. The page still goes
/// with the run: the script's limit ends it, and the per-command host,
/// started for this run alone, shuts down after it.
fn person_sign_in_session_options(options: &mut Value) {
    let limit = MAX_SESSION_OPEN_TIMEOUT.as_millis() as u64;
    let timeout = options["timeout"].as_u64().unwrap_or(limit).min(limit);
    options["timeout"] = json!(timeout);
    options["keepOpen"] = json!(true);
}

fn electron_browser_session_options(
    timeout: Duration,
    viewport: BrowserViewport,
    headed: bool,
    site_modes: Option<&Value>,
) -> Value {
    let mut options = json!({
        "headless": !headed,
        "startUrl": "about:blank",
        "timeout": timeout.as_millis() as u64,
        "width": viewport.width,
        "height": viewport.height,
    });
    if let Some(site_modes) = site_modes {
        options["siteModes"] = site_modes.clone();
    }
    options
}

#[cfg(unix)]
fn terminate_electron_process_group(pid: u32) {
    let pgid = pid as libc::pid_t;
    unsafe {
        let _ = libc::kill(-pgid, libc::SIGTERM);
    }
    std::thread::sleep(Duration::from_millis(500));
    unsafe {
        let _ = libc::kill(-pgid, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn terminate_electron_process_group(pid: u32) {
    terminate_process(pid);
}

fn read_user_script(path: Option<&Path>) -> Result<String> {
    let mut script = String::new();
    match path {
        Some(path) => {
            fs::File::open(path)
                .with_context(|| format!("opening script {}", path.display()))?
                .read_to_string(&mut script)
                .with_context(|| format!("reading script {}", path.display()))?;
        }
        None => {
            std::io::stdin()
                .read_to_string(&mut script)
                .context("reading browser script from stdin")?;
        }
    }
    Ok(script)
}

fn prepare_browser_script(service: Option<&str>, user_script: &str) -> Result<String> {
    let Some(service) = service else {
        return Ok(user_script.to_string());
    };
    let lowered = service.to_ascii_lowercase();
    // The services the usage runtime knows: Claude (`getUsageInfo` and the
    // browser collector's `capture`), ChatGPT, Cursor and Grok (`capture`,
    // milestone AL13), and Gemini, which it refuses (AL12b).
    let default_base_url = match lowered.as_str() {
        "claude" => "https://claude.ai",
        "gemini" => "https://gemini.google.com",
        "chatgpt" => "https://chatgpt.com",
        "cursor" => "https://cursor.com",
        "grok" => "https://grok.com",
        _ => return Ok(user_script.to_string()),
    };
    let base_url = std::env::var("AH_BROWSER_USAGE_BASE_URL")
        .ok()
        .unwrap_or_else(|| default_base_url.to_string());
    let runtime = USAGE_SCRIPT_RUNTIME
        .replace("__AH_BROWSER_USAGE_SERVICE__", &js_string(&lowered)?)
        .replace("__AH_BROWSER_USAGE_BASE_URL__", &js_string(&base_url)?);
    Ok(format!("{runtime}\n{user_script}"))
}

fn validate_command_timeout(value: u64) -> Result<Duration> {
    if value < MIN_COMMAND_TIMEOUT_SECS {
        bail!("--timeout must be >= {MIN_COMMAND_TIMEOUT_SECS} seconds");
    }
    Ok(Duration::from_secs(value))
}

fn default_artifact_output_dir() -> PathBuf {
    std::env::temp_dir().join(format!(
        "ah-browser-artifacts-{}",
        uuid::Uuid::now_v7().simple()
    ))
}

fn output_parent_dir(path: &Path) -> Result<PathBuf> {
    Ok(match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => std::env::current_dir().context("resolving current directory")?,
    })
}

fn output_file_name(path: &Path) -> Result<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            anyhow!(
                "output path must include a UTF-8 file name: {}",
                path.display()
            )
        })
}

fn ensure_output_can_be_created(path: &Path) -> Result<()> {
    if path.exists() {
        bail!(
            "refusing to overwrite existing output file: {}",
            path.display()
        );
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
    }
    Ok(())
}

fn materialize_artifacts(
    artifacts: &[BrowserRpcArtifact],
    output_dir: &Path,
) -> Result<Vec<BrowserRpcArtifact>> {
    fs::create_dir_all(output_dir).with_context(|| format!("creating {}", output_dir.display()))?;
    let mut manifest = Vec::new();
    for artifact in artifacts {
        let relative = safe_relative_artifact_path(&artifact.path)?;
        let target = output_dir.join(&relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let body = artifact
            .body_base64
            .as_ref()
            .ok_or_else(|| anyhow!("artifact {} did not include a body", artifact.path))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(body)
            .with_context(|| format!("decoding artifact {}", artifact.path))?;
        fs::write(&target, &bytes).with_context(|| format!("writing {}", target.display()))?;
        let mut entry = artifact.clone();
        entry.body_base64 = None;
        entry.bytes = bytes.len() as u64;
        entry.path = relative.display().to_string();
        manifest.push(entry);
    }
    Ok(manifest)
}

fn safe_relative_artifact_path(path: &str) -> Result<PathBuf> {
    let candidate = PathBuf::from(path);
    if candidate.is_absolute() {
        bail!("artifact path must be relative: {path}");
    }
    if candidate
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        bail!("artifact path must not contain '..': {path}");
    }
    Ok(candidate)
}

fn write_dom_output(output: &Path, payload: &Value) -> Result<()> {
    let value = payload.get("value").cloned().unwrap_or(Value::Null);
    match value {
        Value::String(text) => {
            fs::write(output, text).with_context(|| format!("writing {}", output.display()))?;
        }
        other => {
            fs::write(output, serde_json::to_vec_pretty(&other)?)
                .with_context(|| format!("writing {}", output.display()))?;
        }
    }
    Ok(())
}

fn with_payload_fields(payload: Value) -> Value {
    match payload {
        Value::Object(mut map) => {
            map.insert("payload".to_string(), Value::Object(map.clone()));
            Value::Object(map)
        }
        other => json!({ "payload": other }),
    }
}

fn packaged_wait_for(selector: Option<&str>, timeout: Duration) -> Result<String> {
    Ok(match selector {
        Some(selector) => match selector.strip_prefix("text=") {
            Some(text) => format!(
                r#"
await browser.waitForText({needle}, {{ timeout: {timeout_ms} }});
"#,
                needle = js_string(text)?,
                timeout_ms = timeout.as_millis(),
            ),
            None => format!(
                "await browser.waitFor({}, {{ state: \"visible\", timeout: {timeout_ms} }});",
                js_string(selector)?,
                timeout_ms = timeout.as_millis(),
            ),
        },
        None => String::new(),
    })
}

fn screenshot_command_script(
    url: Option<&str>,
    timeout: Duration,
    wait_for: Option<&str>,
    artifact_name: &str,
    full_page: bool,
) -> Result<String> {
    let wait = packaged_wait_for(wait_for, timeout)?;
    let scroll_wait_target = screenshot_scroll_wait_target(wait_for, full_page)?;
    let settle = if wait_for.is_some() {
        format!(
            r#"
await browser.evaluate(async (settleMs) => {{
  await new Promise(resolve => {{
    if (typeof requestAnimationFrame === "function") {{
      requestAnimationFrame(() => requestAnimationFrame(resolve));
    }} else {{
      setTimeout(resolve, 0);
    }}
  }});
  await new Promise(resolve => setTimeout(resolve, settleMs));
}}, {WAITED_SCREENSHOT_SETTLE_MS});
"#
        )
    } else {
        String::new()
    };
    let prefer_playwright = wait_for.is_some();
    Ok(format!(
        r#"
{goto}
{wait}
{scroll_wait_target}
{settle}
const shot = await browser.screenshot({artifact_name}, {{ fullPage: {full_page}, preferPlaywright: {prefer_playwright}, keepName: true }});
return {{ path: shot.path, full_page: {full_page} }};
"#,
        goto = goto_line(url, timeout)?,
        wait = wait,
        scroll_wait_target = scroll_wait_target,
        settle = settle,
        artifact_name = js_string(artifact_name)?,
        full_page = full_page,
        prefer_playwright = prefer_playwright,
    ))
}

/// The convenience commands' navigation: `browser.goto(url)`, or nothing
/// when `--url` was omitted and the command acts on the durable instance's
/// current page.
fn goto_line(url: Option<&str>, timeout: Duration) -> Result<String> {
    Ok(match url {
        Some(url) => format!(
            r#"await browser.goto({url}, {{ waitUntil: "domcontentloaded", timeout: {timeout_ms} }});"#,
            url = js_string(url)?,
            timeout_ms = timeout.as_millis(),
        ),
        None => String::new(),
    })
}

fn screenshot_scroll_wait_target(wait_for: Option<&str>, full_page: bool) -> Result<String> {
    let Some(selector) = wait_for else {
        return Ok(String::new());
    };
    if full_page || selector.strip_prefix("text=").is_some() {
        return Ok(String::new());
    }

    Ok(format!(
        r#"
await browser.evaluate((selector) => {{
  const el = document.querySelector(selector);
  if (el && typeof el.scrollIntoView === "function") {{
    el.scrollIntoView({{ block: "center", inline: "nearest" }});
  }}
}}, {});
"#,
        js_string(selector)?,
    ))
}

fn eval_expression_script(js: &str) -> Result<String> {
    let trimmed = js.trim();
    if trimmed.starts_with("function")
        || trimmed.starts_with("async function")
        || contains_top_level_arrow(trimmed)
    {
        return Ok(trimmed.to_string());
    }
    js_string(trimmed)
}

fn contains_top_level_arrow(js: &str) -> bool {
    #[derive(Copy, Clone, Eq, PartialEq)]
    enum StringKind {
        Single,
        Double,
        Template,
    }

    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut string: Option<StringKind> = None;
    let mut escaped = false;
    let mut chars = js.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(kind) = string {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            let terminates = match kind {
                StringKind::Single => ch == '\'',
                StringKind::Double => ch == '"',
                StringKind::Template => ch == '`',
            };
            if terminates {
                string = None;
            }
            continue;
        }

        match ch {
            '\'' => string = Some(StringKind::Single),
            '"' => string = Some(StringKind::Double),
            '`' => string = Some(StringKind::Template),
            '(' => paren_depth += 1,
            '[' => bracket_depth += 1,
            '{' => brace_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            '}' => brace_depth = brace_depth.saturating_sub(1),
            '=' if chars.peek() == Some(&'>')
                && paren_depth == 0
                && bracket_depth == 0
                && brace_depth == 0 =>
            {
                return true;
            }
            _ => {}
        }
    }

    false
}

fn js_string(value: &str) -> Result<String> {
    serde_json::to_string(value).context("serializing JavaScript string")
}

fn option_js_string(value: Option<&str>) -> Result<String> {
    value
        .map(js_string)
        .transpose()
        .map(|value| value.unwrap_or_else(|| "null".to_string()))
}

fn png_dimensions(bytes: &[u8], path: &Path) -> Result<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        bail!("not a PNG: {}", path.display());
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Ok((width, height))
}

fn validate_screenshot_output(path: &Path, require_painted_content: bool) -> Result<(u32, u32)> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("screenshot artifact was not written: {}", path.display()))?;
    if metadata.len() == 0 {
        bail!("screenshot artifact is empty: {}", path.display());
    }

    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let (width, height) = png_dimensions(&bytes, path)
        .with_context(|| format!("validating screenshot artifact {}", path.display()))?;
    if width == 0 || height == 0 {
        bail!(
            "screenshot artifact has invalid dimensions {}x{}: {}",
            width,
            height,
            path.display()
        );
    }
    if require_painted_content
        && matches!(
            png_has_pixel_variation(&bytes)
                .with_context(|| format!("checking screenshot content {}", path.display()))?,
            Some(false)
        )
    {
        bail!(
            "screenshot artifact appears blank or single-color after wait condition: {}",
            path.display()
        );
    }
    Ok((width, height))
}

fn png_has_pixel_variation(bytes: &[u8]) -> Result<Option<bool>> {
    let Some((info, compressed_idat)) = parse_png_for_content_check(bytes)? else {
        return Ok(None);
    };
    let Some(layout) = PngScanlineLayout::for_info(&info) else {
        return Ok(None);
    };

    let mut decoder = flate2::read::ZlibDecoder::new(&compressed_idat[..]);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).context("inflate PNG IDAT")?;
    let expected_len = (layout.row_bytes + 1)
        .checked_mul(info.height as usize)
        .context("PNG dimensions overflow")?;
    if raw.len() < expected_len {
        bail!(
            "PNG IDAT decoded to {} bytes, expected at least {}",
            raw.len(),
            expected_len
        );
    }

    let mut previous = vec![0_u8; layout.row_bytes];
    let mut current = vec![0_u8; layout.row_bytes];
    let mut first_pixel: Option<Vec<u8>> = None;
    for row in 0..info.height as usize {
        let row_offset = row * (layout.row_bytes + 1);
        let filter = raw[row_offset];
        let scanline = &raw[row_offset + 1..row_offset + 1 + layout.row_bytes];
        unfilter_png_scanline(
            filter,
            scanline,
            &previous,
            &mut current,
            layout.bytes_per_pixel,
        )
        .with_context(|| format!("decode PNG row {row}"))?;
        for pixel in current.chunks_exact(layout.channels) {
            if let Some(first) = first_pixel.as_ref() {
                if pixel != first.as_slice() {
                    return Ok(Some(true));
                }
            } else {
                first_pixel = Some(pixel.to_vec());
            }
        }
        previous.copy_from_slice(&current);
    }

    Ok(first_pixel.map(|_| false))
}

#[derive(Debug, Clone, Copy)]
struct PngContentInfo {
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
}

#[derive(Debug, Clone, Copy)]
struct PngScanlineLayout {
    channels: usize,
    bytes_per_pixel: usize,
    row_bytes: usize,
}

impl PngScanlineLayout {
    fn for_info(info: &PngContentInfo) -> Option<Self> {
        if info.bit_depth != 8 || info.width == 0 || info.height == 0 {
            return None;
        }
        let channels: usize = match info.color_type {
            0 => 1,
            2 => 3,
            6 => 4,
            _ => return None,
        };
        let row_bytes = channels.checked_mul(info.width as usize)?;
        Some(Self {
            channels,
            bytes_per_pixel: channels,
            row_bytes,
        })
    }
}

fn parse_png_for_content_check(bytes: &[u8]) -> Result<Option<(PngContentInfo, Vec<u8>)>> {
    if bytes.len() < 8 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Ok(None);
    }

    let mut offset = 8usize;
    let mut info = None;
    let mut idat = Vec::new();
    while offset + 12 <= bytes.len() {
        let length = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let data_start = offset + 8;
        let data_end = data_start.checked_add(length).context("PNG chunk length overflow")?;
        if data_end + 4 > bytes.len() {
            bail!("PNG chunk overruns file");
        }
        let data = &bytes[data_start..data_end];
        match chunk_type {
            b"IHDR" if data.len() == 13 => {
                info = Some(PngContentInfo {
                    width: u32::from_be_bytes([data[0], data[1], data[2], data[3]]),
                    height: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
                    bit_depth: data[8],
                    color_type: data[9],
                });
            }
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        offset = data_end + 4;
    }

    Ok(info.and_then(|info| (!idat.is_empty()).then_some((info, idat))))
}

fn unfilter_png_scanline(
    filter: u8,
    scanline: &[u8],
    previous: &[u8],
    current: &mut [u8],
    bytes_per_pixel: usize,
) -> Result<()> {
    if scanline.len() != current.len() || previous.len() != current.len() {
        bail!("PNG row length mismatch");
    }
    for index in 0..scanline.len() {
        let left = if index >= bytes_per_pixel {
            current[index - bytes_per_pixel]
        } else {
            0
        };
        let up = previous[index];
        let up_left = if index >= bytes_per_pixel {
            previous[index - bytes_per_pixel]
        } else {
            0
        };
        current[index] = match filter {
            0 => scanline[index],
            1 => scanline[index].wrapping_add(left),
            2 => scanline[index].wrapping_add(up),
            3 => scanline[index].wrapping_add(((left as u16 + up as u16) / 2) as u8),
            4 => scanline[index].wrapping_add(paeth_predictor(left, up, up_left)),
            other => bail!("unsupported PNG filter type {other}"),
        };
    }
    Ok(())
}

fn paeth_predictor(left: u8, up: u8, up_left: u8) -> u8 {
    let left = left as i32;
    let up = up as i32;
    let up_left = up_left as i32;
    let p = left + up - up_left;
    let pa = (p - left).abs();
    let pb = (p - up).abs();
    let pc = (p - up_left).abs();
    if pa <= pb && pa <= pc {
        left as u8
    } else if pb <= pc {
        up as u8
    } else {
        up_left as u8
    }
}

fn resolve_profile_seed(profile: Option<&str>, service: Option<&str>) -> Result<String> {
    if let Some(profile) = profile {
        return Ok(agent_browser_profiles::resolve_profile_name(Some(profile))?);
    }
    if let Some(service) = service {
        let url = service_entry_url(service)?;
        let origin = Url::parse(&url).with_context(|| format!("parsing service URL {url}"))?;
        let profiles = agent_browser_profiles::discover_profiles(&origin, None)?;
        return match profiles.as_slice() {
            [profile] => Ok(profile.name.clone()),
            [] => Ok(agent_browser_profiles::resolve_profile_name(None)?),
            many => {
                let names =
                    many.iter().map(|profile| profile.name.as_str()).collect::<Vec<_>>().join(", ");
                bail!("multiple browser profiles match service '{service}': {names}");
            }
        };
    }
    Ok(agent_browser_profiles::resolve_profile_name(None)?)
}

fn print_human_browser_result(command: &str, envelope: &Value) -> Result<()> {
    match command {
        "run-script" => {
            write_browser_stdout_line(&serde_json::to_string_pretty(
                &envelope["result"]["payload"],
            )?)?;
        }
        "screenshot" => {
            write_browser_stdout_line(
                envelope["result"]["path"].as_str().unwrap_or("screenshot written"),
            )?;
        }
        // `result` repeats an object payload's fields beside `payload` (for
        // `--json` consumers); people get the payload once.
        "eval" => {
            let value = &envelope["result"]["payload"]["value"];
            match value.as_str() {
                Some(text) => write_browser_stdout_line(text)?,
                None => write_browser_stdout_line(&serde_json::to_string_pretty(value)?)?,
            }
        }
        "dom" | "network" => {
            write_browser_stdout_line(&serde_json::to_string_pretty(
                &envelope["result"]["payload"],
            )?)?;
        }
        _ => write_browser_stdout_line(&serde_json::to_string_pretty(envelope)?)?,
    }
    Ok(())
}

fn write_browser_stdout_line(text: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    write_browser_stdout_line_to(&mut stdout, text)
}

fn write_browser_stdout_line_to<W: Write>(writer: &mut W, text: &str) -> Result<()> {
    match writer.write_all(text.as_bytes()).and_then(|_| writer.write_all(b"\n")) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error).context("failed to write browser command output"),
    }
}

struct CreateInstanceOptions {
    profile: String,
    name: Option<String>,
    idle_timeout: Duration,
    headed: bool,
    /// Start a durable host (Electron kept open with one page) instead of a
    /// keepalive. Explicit creation (`instance new`, `--new`) asks for it;
    /// implicit auto-creation and `doctor --new` do not.
    durable: bool,
    viewport: BrowserViewport,
}

/// The test script backends (`AH_BROWSER_SCRIPT_BACKEND=local|playwright`)
/// run a fresh Node runtime per command and never use an Electron host.
fn script_backend_is_node_runtime() -> bool {
    matches!(
        std::env::var("AH_BROWSER_SCRIPT_BACKEND").as_deref(),
        Ok("local" | "playwright")
    )
}

async fn create_instance(options: CreateInstanceOptions) -> Result<Entity> {
    let profile_dir = agent_browser_profiles::resolve_profile_dir(Some(&options.profile))
        .with_context(|| format!("resolving browser profile '{}'", options.profile))?;
    ensure_profile_exists_for_new_instance(&options.profile, &profile_dir)?;
    let profile = validate_profile(&options.profile, &profile_dir)?;
    ensure_unique_name(options.name.as_deref())?;

    let registry = Registry::open(EntityKind::Browser)?;
    if let Some(existing) = alive_for_profile(&registry, &profile.name)? {
        eprintln!(
            "Browser profile '{}' already has an alive instance: {}",
            profile.name, existing.id
        );
        std::process::exit(EXIT_TEMPFAIL);
    }

    let id = new_instance_id();
    let lock_path = profile.path.join(PROFILE_LOCK_FILE);
    let lock = acquire_profile_lock(&lock_path, &id, &profile.name)?;

    let durable = options.durable && !script_backend_is_node_runtime();
    let mut host = spawn_lifecycle_host(&LifecycleHostSpawn {
        id: &id,
        profile_root: &profile.path,
        idle_timeout: options.idle_timeout,
        durable,
        headed: options.headed,
        viewport: options.viewport,
    })?;
    let host_pid = host.id();

    let host_info = match read_process_info(host_pid)? {
        Some(info) => info,
        None => bail!("browser lifecycle host exited before registration"),
    };
    let owner = owner_process_ref()?;

    let entity = registry.register(NewEntity {
        id: id.clone(),
        name: options.name,
        profile: profile.name.clone(),
        pid: host_pid,
        pid_start_time: host_info.start_time,
        owner_pid: owner.pid,
        owner_pid_start_time: owner.start_time,
        rpc_endpoint: Some(crate::browser_host::endpoint_for(
            durable,
            &profile.path,
            options.headed,
        )),
        idle_timeout: options.idle_timeout,
    })?;

    if let Some(status) = host.try_wait().context("checking browser lifecycle host readiness")? {
        let _ = registry.remove(&id);
        bail!("browser lifecycle host exited during registration: {status}");
    }
    if durable {
        // `instance new` returns once the page is open, so the next command
        // (or the person, for a headed instance) finds it there.
        let state = crate::browser_host::wait_for_host_state(&id, &mut host);
        let failure = match state {
            Ok(crate::browser_host::HostState::Ready(_)) => None,
            Ok(crate::browser_host::HostState::PerCommand { reason }) => {
                eprintln!("Warning: {reason}");
                None
            }
            Ok(crate::browser_host::HostState::Failed { message }) => Some(anyhow!(message)),
            Err(err) => Some(err),
        };
        if let Some(err) = failure {
            let _ = registry.remove(&id);
            let _ = host.kill();
            let _ = host.wait();
            crate::browser_host::remove_host_state(&id);
            return Err(err.context(format!(
                "starting the Electron automation host for browser instance {id}"
            )));
        }
    }
    std::mem::forget(host);

    rewrite_profile_lock(
        &lock_path,
        &BrowserProfileLock {
            instance_id: entity.id.clone(),
            pid: entity.pid,
            pid_start_time: entity.pid_start_time,
            profile: entity.profile.clone(),
        },
    )
    .with_context(|| format!("updating profile lock {}", lock_path.display()))?;
    std::mem::forget(lock);

    Ok(entity)
}

fn ensure_profile_exists_for_new_instance(profile_name: &str, profile_dir: &Path) -> Result<()> {
    if profile_dir.exists() {
        return Ok(());
    }
    // A session is granted profiles the operator set up; the daemon's host
    // never makes up one a session names.
    if daemon_hosted_run() {
        bail!("browser profile '{profile_name}' does not exist on the daemon's host");
    }
    write_new_profile_layout(profile_name, profile_dir)
}

/// Give `profile_dir` the layout every new managed profile starts with: the
/// Chromium `Default` directory and a fresh `metadata.json` naming
/// `profile_name`.
///
/// Existing cookie databases are left alone, so a profile whose cookies were
/// written before it had metadata (onboarding's cookie migration does that)
/// becomes a complete profile without losing them.
pub(crate) fn write_new_profile_layout(profile_name: &str, profile_dir: &Path) -> Result<()> {
    let chromium_dir = profile_dir.join("browsers").join("chromium").join("Default");
    fs::create_dir_all(&chromium_dir).with_context(|| {
        format!(
            "creating browser profile directory {}",
            chromium_dir.display()
        )
    })?;

    let now = Utc::now();
    let metadata = agent_browser_profiles::ProfileMetadata {
        schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
        profile_name: profile_name.to_string(),
        description: None,
        created_at: now,
        updated_at: now,
        created_by: vec![
            "ah-browser".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
        ],
        login_expectations: Vec::new(),
        ..agent_browser_profiles::ProfileMetadata::default()
    };
    let metadata_path = profile_dir.join(agent_browser_profiles::METADATA_FILE_NAME);
    metadata.write_to(&metadata_path).with_context(|| {
        format!(
            "writing browser profile metadata {}",
            metadata_path.display()
        )
    })?;
    // A profile created after a site pack was enabled gets its rules.
    crate::browser_site_pack::apply_enabled_pack_rules(profile_dir)?;

    Ok(())
}

fn validate_idle_timeout(value: u64) -> Result<u64> {
    if value > MAX_IDLE_TIMEOUT_SECS {
        bail!("--idle-timeout must be <= {MAX_IDLE_TIMEOUT_SECS} seconds");
    }
    Ok(value)
}

fn validate_profile(
    expected_name: &str,
    profile_dir: &Path,
) -> Result<agent_browser_profiles::DiscoveredProfile> {
    // Fail closed: a real-site sign-in that died while its site was widened
    // to `agent` has its configured mode put back before anything drives
    // the profile (Browser-Command.md § The real-site suite, Consoles).
    crate::browser_real_sites::restore_interrupted_sign_in(profile_dir).with_context(|| {
        format!("restoring the site modes of browser profile '{expected_name}'")
    })?;
    let profile = agent_browser_profiles::load_profile(profile_dir)
        .with_context(|| format!("loading browser profile '{expected_name}'"))?;
    if profile.name != expected_name {
        bail!(
            "profile metadata name '{}' does not match requested profile '{}'",
            profile.name,
            expected_name
        );
    }
    profile_site_policy(&profile)?;
    ensure_readable_dir(&profile.path.join("browsers").join("chromium"))?;
    Ok(profile)
}

/// The profile's per-site modes (BRW-AREQ3). A malformed `siteModes` block
/// is an error: `ah browser` never drives a profile whose restrictions it
/// cannot read, so a typo cannot silently lift one.
fn profile_site_policy(
    profile: &agent_browser_profiles::DiscoveredProfile,
) -> Result<agent_browser_profiles::SitePolicy> {
    profile.metadata.site_policy().map_err(|err| {
        anyhow!(
            "browser profile '{}' has an invalid {} block in {}: {err}; `ah browser` will not \
             drive this profile until it is fixed (see specs/Agent-Browsers/\
             Agent-Browser-Profiles.md, Site modes)",
            profile.name,
            agent_browser_profiles::SITE_MODES_KEY,
            profile.path.join(agent_browser_profiles::METADATA_FILE_NAME).display()
        )
    })
}

fn ensure_readable_dir(path: &Path) -> Result<()> {
    if !path.is_dir() {
        bail!("required directory is missing: {}", path.display());
    }
    fs::read_dir(path)
        .with_context(|| format!("required directory is not readable: {}", path.display()))?;
    Ok(())
}

fn ensure_unique_name(name: Option<&str>) -> Result<()> {
    let Some(name) = name else {
        return Ok(());
    };
    let registry = Registry::open(EntityKind::Browser)?;
    if registry
        .list()?
        .iter()
        .any(|entity| entity.name.as_deref().is_some_and(|entity_name| entity_name == name))
    {
        bail!("browser instance name is already in use: {name}");
    }
    Ok(())
}

/// A new `ah browser` instance id: `b-` and 12 hex digits of randomness. The
/// digits are the random bits of a v4 UUID, never the leading digits of a v7
/// one: those are its millisecond timestamp, so two `new` commands started in
/// the same millisecond got the same id, registered one entity together and
/// failed each other's write of it.
fn new_instance_id() -> String {
    format!("b-{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

fn alive_for_profile(registry: &Registry, profile: &str) -> Result<Option<Entity>> {
    Ok(registry.list()?.into_iter().find(|entity| entity.profile == profile))
}

/// Take the profile lock for a new `ah browser` instance; a profile another
/// live instance holds ends the command with `EX_TEMPFAIL`, as before the lock
/// moved to [`crate::browser_profile_lock`].
fn acquire_profile_lock(
    lock_path: &Path,
    instance_id: &str,
    profile: &str,
) -> Result<ReservedProfileLock> {
    match try_acquire_profile_lock(lock_path, instance_id, profile) {
        Ok(lock) => Ok(lock),
        Err(ProfileLockError::Held(existing)) => {
            eprintln!(
                "Browser profile '{}' already has an alive instance: {}",
                existing.profile, existing.instance_id
            );
            std::process::exit(EXIT_TEMPFAIL);
        }
        Err(ProfileLockError::Io(error)) => Err(error),
    }
}

struct LifecycleHostSpawn<'a> {
    id: &'a str,
    profile_root: &'a Path,
    idle_timeout: Duration,
    durable: bool,
    headed: bool,
    viewport: BrowserViewport,
}

fn spawn_lifecycle_host(spawn: &LifecycleHostSpawn<'_>) -> Result<std::process::Child> {
    let exe = std::env::current_exe().context("resolving current ah executable")?;
    let mut command = Command::new(exe);
    command
        .arg("browser")
        .arg("internal-host")
        .arg("--id")
        .arg(spawn.id)
        .arg("--profile-root")
        .arg(spawn.profile_root)
        .arg("--idle-timeout")
        .arg(spawn.idle_timeout.as_secs().to_string());
    if spawn.durable {
        command.arg("--durable").arg("--viewport-size").arg(format!(
            "{}x{}",
            spawn.viewport.width, spawn.viewport.height
        ));
        if spawn.headed {
            command.arg("--headed");
        }
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    configure_lifecycle_host_process_group(&mut command);
    // Windows: the three `Stdio::null()` streams and `DETACHED_PROCESS` above
    // only control the host's *own* std handles and console — they do NOT stop
    // it from inheriting the caller's other inheritable handles. Rust's
    // `Command` always spawns with `bInheritHandles=TRUE`, so the detached host
    // would otherwise inherit `ah browser run-script`'s stdout/stderr — which,
    // when the CLI is driven by a `spawn()`-style parent that captures those via
    // a pipe (the M66 Playwright E2E's `runAhCommand`), keeps the pipe's write
    // end open for the host's full `--idle-timeout` (30 min). The parent then
    // never observes EOF/`close` and hangs. Clearing the inherit flag on our own
    // std handles right before the spawn ensures the host inherits only the NUL
    // handles Rust marks inheritable for it. No-op on non-Windows.
    deny_caller_std_handle_inheritance();
    command.spawn().context("spawning browser lifecycle host")
}

/// Clear `HANDLE_FLAG_INHERIT` on this process's std handles (Windows only).
///
/// Prevents a subsequently spawned detached child from inheriting the caller's
/// captured stdout/stderr pipe handles. See the call site in
/// [`spawn_lifecycle_host`] for the failure this guards against. `ah browser
/// run-script` writes its result envelope to its own stdout (unaffected by the
/// inherit flag) and spawns its script runtime with explicit piped stdio, so
/// clearing inheritance here is safe.
#[cfg(windows)]
fn deny_caller_std_handle_inheritance() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};

    for raw in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        if !raw.is_null() {
            // SAFETY: `raw` is a live OS handle borrowed from a std stream that
            // outlives this call; `SetHandleInformation` only mutates the
            // inherit bit and cannot invalidate it.
            unsafe {
                SetHandleInformation(raw as HANDLE, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

#[cfg(not(windows))]
fn deny_caller_std_handle_inheritance() {}

#[cfg(unix)]
fn configure_lifecycle_host_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    command.process_group(0);
}

#[cfg(windows)]
fn configure_lifecycle_host_process_group(command: &mut Command) {
    use std::os::windows::process::CommandExt;

    // Detach the lifecycle host from the parent's console/process group so
    // it survives the parent `ah.exe` exit. Critically, `DETACHED_PROCESS`
    // together with the three `Stdio::null()` streams above prevents the
    // grandchild from inheriting the calling harness's stdout/stderr pipes
    // (which happens by default on Windows because `CreateProcessW` uses
    // `bInheritHandles=TRUE` in Rust's `Command`). Without this flag the
    // internal host holds those pipes open for its full `--idle-timeout`
    // (30 min by default) and the caller — e.g. `spawn`-invoked
    // `ah browser run-script` in the M66 Playwright E2E — never observes
    // the `close` event and hangs indefinitely.
    // Values are from Windows API documentation (winbase.h); we hard-code
    // them here to avoid pulling `windows-sys` for two integer constants.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
}

#[cfg(not(any(unix, windows)))]
fn configure_lifecycle_host_process_group(_command: &mut Command) {}

async fn wait_for_registration(registry: &Registry, id: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if registry.get(id)?.is_some() {
            return Ok(());
        }
        sleep(Duration::from_millis(50)).await;
    }
    bail!("timed out waiting for registration {id}");
}

fn browser_registration_timeout() -> Result<Duration> {
    let configured = std::env::var(BROWSER_REGISTRATION_TIMEOUT_ENV).ok();
    browser_registration_timeout_from(configured.as_deref())
}

fn browser_registration_timeout_from(configured: Option<&str>) -> Result<Duration> {
    let seconds = configured
        .filter(|raw| !raw.trim().is_empty())
        .map(|raw| {
            raw.parse::<u64>().with_context(|| {
                format!("{BROWSER_REGISTRATION_TIMEOUT_ENV} must be a positive integer")
            })
        })
        .transpose()?
        .unwrap_or(DEFAULT_BROWSER_REGISTRATION_TIMEOUT_SECS);
    if seconds == 0 {
        bail!("{BROWSER_REGISTRATION_TIMEOUT_ENV} must be greater than zero");
    }
    Ok(Duration::from_secs(seconds))
}

fn owner_process_ref() -> Result<ProcessRef> {
    let self_pid = std::process::id();
    let self_info = read_process_info(self_pid)?
        .ok_or_else(|| anyhow!("current process {self_pid} is not visible"))?;
    let parent_info = read_process_info(self_info.ppid)?
        .ok_or_else(|| anyhow!("parent process {} is not visible", self_info.ppid))?;
    Ok(ProcessRef {
        pid: parent_info.pid,
        start_time: parent_info.start_time,
    })
}

fn resolve_target_instance(
    registry: &Registry,
    explicit: Option<&str>,
    profile: Option<&str>,
) -> Result<Option<Entity>> {
    if let Some(id_or_name) = explicit {
        return match registry.get(id_or_name)? {
            Some(entity) => Ok(Some(entity)),
            None => {
                eprintln!("Browser instance not found: {id_or_name}");
                std::process::exit(EXIT_UNAVAILABLE);
            }
        };
    }

    if let Ok(value) = std::env::var(EntityKind::Browser.env_var()) {
        if !value.trim().is_empty() {
            return match registry.get(value.trim())? {
                Some(entity) => Ok(Some(entity)),
                None => {
                    eprintln!(
                        "{} points to a missing browser instance: {}",
                        EntityKind::Browser.env_var(),
                        value.trim()
                    );
                    std::process::exit(EXIT_UNAVAILABLE);
                }
            };
        }
    }

    Ok(registry.resolve_default(std::process::id(), profile)?)
}

/// What `instance list/info` know about an instance's host.
struct InstanceView {
    /// `durable` (a host keeps the page open) or `per-command`.
    mode: &'static str,
    headed: bool,
    endpoint: Option<crate::browser_host::HostEndpoint>,
}

fn instance_view(entity: &Entity) -> InstanceView {
    let (durable, headed) = crate::browser_host::endpoint_mode(entity.rpc_endpoint.as_deref());
    let endpoint = durable
        .then(|| crate::browser_host::read_host_state(&entity.id).ok().flatten())
        .flatten()
        .and_then(|file| match file.state {
            crate::browser_host::HostState::Ready(endpoint) => Some(endpoint),
            _ => None,
        });
    InstanceView {
        mode: if endpoint.is_some() {
            "durable"
        } else {
            "per-command"
        },
        headed,
        endpoint,
    }
}

/// The current URL of a durable instance's page, asked of its host.
fn durable_current_url(endpoint: &crate::browser_host::HostEndpoint) -> Option<String> {
    let response = crate::browser_host::call_host(
        endpoint,
        crate::browser_host::HostRequestBody::Status,
        crate::browser_host::status_wait(),
    )
    .ok()??;
    response.value?.get("current_url")?.as_str().map(str::to_string)
}

fn entity_json(entity: &Entity) -> Value {
    entity_json_with_url(entity, None)
}

fn entity_json_with_url(entity: &Entity, current_url: Option<&str>) -> Value {
    let view = instance_view(entity);
    let mut value = serde_json::to_value(entity).expect("entity serializes");
    if let Value::Object(ref mut map) = value {
        map.insert(
            "current_url".to_string(),
            Value::String(current_url.unwrap_or("about:blank").to_string()),
        );
        map.insert(
            "loaded_state".to_string(),
            Value::String(
                if view.endpoint.is_some() {
                    "page-open"
                } else {
                    "lifecycle-ready"
                }
                .to_string(),
            ),
        );
        map.insert("cookies_count".to_string(), Value::Number(0.into()));
        map.insert("mode".to_string(), Value::String(view.mode.to_string()));
        map.insert("headed".to_string(), Value::Bool(view.headed));
    }
    value
}

fn display_entity_name(entity: &Entity) -> &str {
    entity.name.as_deref().unwrap_or(&entity.id)
}

fn print_shell_banner(entity: &Entity) {
    let idle = if entity.idle_timeout_seconds == 0 {
        "disabled".to_string()
    } else {
        format!("{}s", entity.idle_timeout_seconds)
    };
    println!(
        "Active ah browser instance: {} (profile: {}, idle: {})",
        display_entity_name(entity),
        entity.profile,
        idle
    );
}

fn spawn_instance_shell(entity: &Entity) -> Result<i32> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    let status = Command::new(&shell)
        .arg("-i")
        .env(EntityKind::Browser.env_var(), &entity.id)
        .status()
        .with_context(|| format!("spawning interactive shell {shell}"))?;
    Ok(status.code().unwrap_or(1))
}

fn kill_one(registry: &Registry, target: &str) -> Result<Option<String>> {
    let entity = match registry.get(target)? {
        Some(entity) => entity,
        None => return Ok(None),
    };

    let id = entity.id.clone();
    let profile_dir = agent_browser_profiles::resolve_profile_dir(Some(&entity.profile))
        .with_context(|| format!("resolving browser profile '{}'", entity.profile))?;
    let lock_path = profile_dir.join(PROFILE_LOCK_FILE);

    let _ = registry.remove(&entity.id)?;
    terminate_process(entity.pid);
    remove_lock_if_matches(&lock_path, &entity.id);
    // The host removes it too on its way out; a host that died first cannot.
    crate::browser_host::remove_host_state(&entity.id);
    Ok(Some(id))
}

fn terminate_process(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }

    #[cfg(not(unix))]
    {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        let mut system = System::new();
        let target = Pid::from_u32(pid);
        // Off Linux sysinfo reads only the pid asked for, so this check keeps it
        // (`ah_proc_contain::identity` falls back to the same call; RA-M6).
        #[allow(clippy::disallowed_methods)]
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[target]),
            true,
            ProcessRefreshKind::everything(),
        );
        if let Some(process) = system.process(target) {
            let _ = process.kill();
        }
    }
}

/// Kill the full process tree rooted at `pid`.
///
/// Windows-specific concern: `Command::kill()` only calls
/// `TerminateProcess` on the direct child (the node.exe running the
/// Playwright / local runtime), NOT on the grandchild browser
/// subprocess (chrome.exe) node spawns. That grandchild inherits the
/// pipe handles we created for the child, so if it survives after a
/// timeout our reader threads block on `read_to_string` forever and
/// `ah browser run-script` never returns (observed as a 300s+ hang in
/// the WebUI M66 e2e test on 2026-07-21). `taskkill /F /T /PID`
/// walks the tree and kills every descendant so the inherited pipe
/// handles close and reader threads unblock. On Unix the pipe cleanup
/// path is already handled by `child.kill()` + process-group signals,
/// so this helper is a no-op there.
fn terminate_script_runtime_tree(pid: u32) {
    #[cfg(not(unix))]
    {
        use std::process::{Command, Stdio};
        // `taskkill` returns non-zero when the tree is already gone, which
        // is fine — we're only firing it as a best-effort cleanup.
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        let _ = pid;
    }
}

async fn check_electron_launch(canary_mode: DoctorCanaryMode) -> DoctorCheck {
    if canary_mode.is_local() {
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(err) => {
                return DoctorCheck::fail("electron_launcher", err.to_string());
            }
        };
        return match Command::new(exe)
            .args(["browser", "internal-electron-probe"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => DoctorCheck::pass(
                "electron_launcher",
                "local test probe launched successfully",
            ),
            Ok(status) => DoctorCheck::fail(
                "electron_launcher",
                format!("local test probe exited with {status}"),
            ),
            Err(err) => DoctorCheck::fail("electron_launcher", err.to_string()),
        };
    }

    match ah_core::nodejs_interpreter::find_electron_for_automation() {
        Ok(config) => match validate_electron_launcher_config(&config) {
            Ok(()) => DoctorCheck::pass(
                "electron_launcher",
                format!("resolved Electron at {}", config.binary_path.display()),
            ),
            Err(err) => DoctorCheck::fail("electron_launcher", err.to_string()),
        },
        Err(err) => DoctorCheck::fail("electron_launcher", err.to_string()),
    }
}

fn validate_electron_launcher_config(
    config: &ah_core::nodejs_interpreter::ElectronLaunchConfig,
) -> Result<()> {
    if !is_bare_electron_path(&config.binary_path) {
        return Ok(());
    }

    if let Some(app_entry) = unresolved_bare_electron_app_entry(&config.binary_path)? {
        return Err(bare_electron_missing_app_error(
            &config.binary_path,
            &app_entry,
        ));
    }

    if config.pre_args.is_empty() {
        let app_entry = PathBuf::from("electron-app").join("dist-electron").join("index.js");
        return Err(bare_electron_missing_app_error(
            &config.binary_path,
            &app_entry,
        ));
    }

    for app_dir in &config.pre_args {
        let app_entry = Path::new(app_dir).join("dist-electron").join("index.js");
        if !app_entry.is_file() {
            return Err(bare_electron_missing_app_error(
                &config.binary_path,
                &app_entry,
            ));
        }
    }

    Ok(())
}

fn app_entry_for_node_modules_dir(node_modules_dir: &Path) -> Option<PathBuf> {
    let package_root = node_modules_dir.parent()?;
    if package_root.file_name().and_then(|name| name.to_str()) == Some("electron-app") {
        return Some(package_root.join("dist-electron").join("index.js"));
    }

    Some(package_root.join("electron-app").join("dist-electron").join("index.js"))
}

fn unresolved_bare_electron_app_entry(binary_path: &Path) -> Result<Option<PathBuf>> {
    if let Some(entry) = app_entry_for_node_modules_electron(binary_path) {
        if !entry.is_file() {
            return Ok(Some(entry));
        }
        // A node_modules-based Electron install with a built `dist-electron/
        // index.js` co-located next to it is a complete launcher configuration
        // on its own. Do NOT fall through to probe the current-directory
        // ancestors for a missing repo-checkout entry: the resolved binary is
        // self-sufficient and the checkout is irrelevant when the caller is
        // running from a directory whose ancestors happen to include an
        // `electron-app/` that hasn't been built.
        return Ok(None);
    }

    let cwd = std::env::current_dir().context("resolving current directory")?;
    if let Some(entry) = missing_app_entry_from_checkout(&cwd) {
        return Ok(Some(entry));
    }
    if let Some(entry) = cwd.ancestors().skip(1).find_map(missing_app_entry_from_checkout) {
        return Ok(Some(entry));
    }

    Ok(None)
}

fn missing_app_entry_from_checkout(dir: &Path) -> Option<PathBuf> {
    let electron_app_dir = dir.join("electron-app");
    if !electron_app_dir.is_dir() {
        return None;
    }

    let app_entry = electron_app_dir.join("dist-electron").join("index.js");
    (!app_entry.is_file()).then_some(app_entry)
}

fn app_entry_for_node_modules_electron(binary_path: &Path) -> Option<PathBuf> {
    let electron_dir = binary_path.ancestors().find(|ancestor| {
        ancestor.file_name().and_then(|name| name.to_str()) == Some("electron")
            && ancestor
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str())
                == Some("node_modules")
    })?;

    app_entry_for_node_modules_dir(electron_dir.parent()?)
}

fn is_bare_electron_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| {
            let name = name.to_ascii_lowercase();
            name == "electron" || name == "electron.exe"
        })
        .unwrap_or(false)
}

fn bare_electron_missing_app_error(binary_path: &Path, app_entry: &Path) -> anyhow::Error {
    let relative_hint = Path::new("electron-app").join("dist-electron").join("index.js");
    anyhow!(
        "Resolved bare Electron binary at {}, but no built Agent Harbor Electron app entry was \
         found at {}. Browser automation needs either the Agent Harbor app of the installed \
         agent-harbor package or a development checkout with {}. Run the Electron app build before using browser \
         automation from a checkout.",
        binary_path.display(),
        app_entry.display(),
        relative_hint.display()
    )
}

async fn check_profile_canary(
    profile_root: &Path,
    timeout_secs: u64,
    canary_mode: DoctorCanaryMode,
) -> DoctorCheck {
    if canary_mode.is_local() {
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(err) => return DoctorCheck::fail("profile_bound_canary", err.to_string()),
        };
        return match Command::new(exe)
            .arg("browser")
            .arg("internal-canary-probe")
            .arg("--profile-root")
            .arg(profile_root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => DoctorCheck::pass(
                "profile_bound_canary",
                "local test canary opened the Chromium profile directory",
            ),
            Ok(status) => DoctorCheck::fail(
                "profile_bound_canary",
                format!("local test canary exited with {status}"),
            ),
            Err(err) => DoctorCheck::fail("profile_bound_canary", err.to_string()),
        };
    }

    match run_electron_session_open_canary(profile_root, Duration::from_secs(timeout_secs)).await {
        Ok(instance_id) => DoctorCheck::pass(
            "profile_bound_canary",
            format!("Electron sessionOpen canary returned {instance_id}"),
        ),
        Err(err) => DoctorCheck::fail("profile_bound_canary", err.to_string()),
    }
}

async fn run_electron_session_open_canary(
    profile_root: &Path,
    timeout: Duration,
) -> Result<String> {
    let electron_config = ah_core::nodejs_interpreter::find_electron_for_automation()
        .context("finding Electron automation host")?;
    let display_session = crate::display_session::DisplaySession::ensure()
        .context("ensuring display session for Electron")?;
    let mut client = crate::cloud_coding::ElectronRpcClient::spawn(
        &electron_config,
        profile_root,
        &display_session,
    )?;
    if let Err(err) = client.wait_for_ready(timeout.min(Duration::from_secs(30))) {
        let _ = client.shutdown();
        return Err(err);
    }
    let result = client.call_session_open(
        profile_root,
        json!({
            "headless": true,
            "startUrl": DOCTOR_CANARY_START_URL,
            "timeout": timeout.as_millis() as u64,
            "width": 800,
            "height": 600,
        }),
        Instant::now() + timeout,
    );
    let shutdown_result = client.shutdown();
    match (result, shutdown_result) {
        (Ok(opened), Ok(())) => Ok(opened.instance_id),
        (Err(err), _) => Err(err),
        (Ok(_), Err(err)) => Err(err),
    }
}

/// The rule that makes `service`'s entry URL operator-only in the profile's
/// site modes, if one does.
fn operator_only_service_site(
    profile: Option<&agent_browser_profiles::DiscoveredProfile>,
    service: &str,
) -> Option<String> {
    let policy = profile?.metadata.site_policy().ok()?;
    let url = Url::parse(&service_entry_url(service).ok()?).ok()?;
    let matched = policy.mode_for_url(&url)?;
    (matched.mode == agent_browser_profiles::SiteMode::OperatorOnly).then(|| {
        matched.rule.map_or_else(
            || url.host_str().unwrap_or_default().to_string(),
            |rule| rule.site.to_string(),
        )
    })
}

async fn check_service_entrypoint(service: &str, timeout_secs: u64) -> DoctorCheck {
    let url = match service_entry_url(service) {
        Ok(url) => url,
        Err(err) => return DoctorCheck::fail("service_entrypoint", err.to_string()),
    };

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(5)))
        .build()
    {
        Ok(client) => client,
        Err(err) => return DoctorCheck::fail("service_entrypoint", err.to_string()),
    };

    let head = client.head(&url).send().await;
    let response = match head {
        Ok(response) => response,
        Err(_) => match client.get(&url).send().await {
            Ok(response) => response,
            Err(err) => return DoctorCheck::fail("service_entrypoint", err.to_string()),
        },
    };

    if response.status().is_success() || response.status().is_redirection() {
        DoctorCheck::pass(
            "service_entrypoint",
            format!("{} returned {}", url, response.status()),
        )
    } else {
        DoctorCheck::fail(
            "service_entrypoint",
            format!("{} returned {}", url, response.status()),
        )
    }
}

fn service_entry_url(service: &str) -> Result<String> {
    let lowered = service.to_ascii_lowercase();
    let url = match lowered.as_str() {
        "chatgpt" | "codex" => "https://chatgpt.com".to_string(),
        "claude" => "https://claude.ai".to_string(),
        "gemini" => "https://gemini.google.com".to_string(),
        "grok" => "https://grok.com".to_string(),
        "gmail" => "https://mail.google.com".to_string(),
        "yahoo" => "https://mail.yahoo.com".to_string(),
        "outlook" => "https://outlook.live.com".to_string(),
        raw if raw.starts_with("http://") || raw.starts_with("https://") => raw.to_string(),
        _ => bail!("unknown browser service: {service}"),
    };
    Ok(url)
}

fn print_doctor_report(report: &BrowserDoctorReport) {
    println!("Browser doctor: {}", report.profile);
    if let Some(instance_id) = &report.instance_id {
        println!("Instance: {}", instance_id);
    }
    for check in &report.checks {
        let marker = match check.status {
            DoctorCheckStatus::Pass => "PASS",
            DoctorCheckStatus::Fail => "FAIL",
            DoctorCheckStatus::Skipped => "SKIP",
        };
        println!("  {:<5} {:<24} {}", marker, check.name, check.message);
    }
}

pub async fn collect_doctor_health_for_profiles() -> BrowserDoctorHealth {
    let profiles = match profiles_with_sites() {
        Ok(profiles) => profiles,
        Err(err) => {
            return BrowserDoctorHealth {
                profiles: Vec::new(),
                error: Some(err.to_string()),
            };
        }
    };

    let mut reports = Vec::new();
    let canary_mode = DoctorCanaryMode::from_env();
    for profile in profiles {
        let args = DoctorArgs {
            profile: Some(profile.name),
            instance: None,
            new: false,
            service: None,
            timeout: 60,
            json: true,
        };
        match args.run_report_with_canary_mode(canary_mode).await {
            Ok(report) => reports.push(report),
            Err(err) => reports.push(BrowserDoctorReport {
                profile: profile.path.display().to_string(),
                profile_path: profile.path.display().to_string(),
                instance_id: None,
                ok: false,
                checks: vec![DoctorCheck::fail("browser_doctor", err.to_string())],
            }),
        }
    }

    BrowserDoctorHealth {
        profiles: reports,
        error: None,
    }
}

fn profiles_with_sites() -> Result<Vec<agent_browser_profiles::DiscoveredProfile>> {
    let base_dir = agent_browser_profiles::resolve_base_dir()?;
    if !base_dir.exists() {
        return Ok(Vec::new());
    }

    let mut profiles = Vec::new();
    for entry in fs::read_dir(&base_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if let Ok(profile) = agent_browser_profiles::load_profile(entry.path()) {
            if !profile.metadata.login_expectations.is_empty() {
                profiles.push(profile);
            }
        }
    }
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(profiles)
}

pub fn format_doctor_health_human(health: &BrowserDoctorHealth) -> String {
    let mut out = String::new();
    out.push_str("\nBrowser Automation Doctor\n");
    if let Some(error) = &health.error {
        out.push_str(&format!("  Error: {error}\n"));
        return out;
    }
    if health.profiles.is_empty() {
        out.push_str("  No browser profiles with metadata sites found.\n");
        return out;
    }

    for report in &health.profiles {
        let status = if report.ok { "PASS" } else { "FAIL" };
        out.push_str(&format!("  {} {}\n", status, report.profile));
        for check in &report.checks {
            out.push_str(&format!("    {:?}: {}\n", check.status, check.name));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::new_instance_id;

    /// Instance ids made in the same millisecond differ. They used to be the
    /// leading digits of a v7 UUID, its timestamp, so a tight loop made the same
    /// id again and again, as two `new` commands started together did.
    #[test]
    fn instance_ids_made_together_differ() {
        let ids: Vec<String> = (0..2000).map(|_| new_instance_id()).collect();
        let distinct: std::collections::BTreeSet<&String> = ids.iter().collect();
        assert_eq!(
            distinct.len(),
            ids.len(),
            "repeated ids among {} made at once",
            ids.len()
        );
        assert!(
            ids.iter().all(|id| id.len() == 14 && id.starts_with("b-")),
            "the id keeps its shape: {}",
            ids[0]
        );
    }

    use super::*;

    struct TestLog {
        path: PathBuf,
        file: fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-browser-{}-{}.log",
                name,
                uuid::Uuid::new_v4()
            ));
            let mut file = fs::File::create(&path).expect("create test log");
            writeln!(file, "test={name}").expect("write test name");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        }

        fn failure_context(&self) -> String {
            let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} size={} bytes", self.path.display(), size)
        }
    }

    fn profile_with_site_modes(site_modes: Value) -> agent_browser_profiles::DiscoveredProfile {
        let mut metadata = agent_browser_profiles::ProfileMetadata {
            profile_name: "p".into(),
            ..Default::default()
        };
        metadata.extra.insert(agent_browser_profiles::SITE_MODES_KEY.into(), site_modes);
        agent_browser_profiles::DiscoveredProfile {
            name: "p".into(),
            path: PathBuf::from("/profiles/p"),
            metadata,
        }
    }

    /// `doctor --service` does not probe a service whose site is
    /// operator-only, and does probe it under any other mode.
    #[test]
    #[serial_test::parallel(env)]
    fn test_doctor_skips_operator_only_service_probe() {
        let mut log = TestLog::new("doctor_skips_operator_only_service_probe");
        // `--service` also takes a raw entry URL, which keeps the fixture
        // free of real service names.
        let shop = "https://www.shop.example/";
        let portal = "https://portal.example.net/";
        let operator_only = profile_with_site_modes(json!({
            "sites": [{ "site": "Shop.Example", "mode": "operator-only" }]
        }));
        assert_eq!(
            operator_only_service_site(Some(&operator_only), shop).as_deref(),
            Some("shop.example"),
            "{}",
            log.failure_context()
        );
        assert_eq!(
            operator_only_service_site(Some(&operator_only), portal),
            None
        );
        let by_default = profile_with_site_modes(json!({ "default": "operator-only" }));
        assert_eq!(
            operator_only_service_site(Some(&by_default), portal).as_deref(),
            Some("portal.example.net")
        );
        let read_only = profile_with_site_modes(json!({ "default": "read-only" }));
        assert_eq!(operator_only_service_site(Some(&read_only), shop), None);
        assert_eq!(operator_only_service_site(None, shop), None);
        log.record("operator-only service probe decisions ok");
    }

    /// The site modes reach the Electron host in `sessionOpen`'s options only
    /// when the profile restricts something.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_options_carry_site_modes_only_when_given() {
        let viewport = BrowserViewport::default();
        let plain = electron_browser_session_options(Duration::from_secs(5), viewport, false, None);
        assert!(plain.get("siteModes").is_none());
        assert_eq!(plain["headless"], true);
        let headed = electron_browser_session_options(Duration::from_secs(5), viewport, true, None);
        assert_eq!(headed["headless"], false);
        let wire =
            json!({ "default": "agent", "sites": [{ "site": "a.example", "mode": "read-only" }] });
        let with =
            electron_browser_session_options(Duration::from_secs(5), viewport, false, Some(&wire));
        assert_eq!(with["siteModes"], wire);
        assert_eq!(with["startUrl"], "about:blank");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_browser_os_flag_parses() {
        use clap::Parser;

        // `RunScriptArgs` is a clap `Args`; wrap it so it can be parsed
        // standalone in the test.
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: RunScriptArgs,
        }

        // `--os linux` parses into the shared value-enum and routes to the
        // guest when the host is not Linux.
        let parsed = Wrapper::try_parse_from(["run-script", "script.js", "--os", "linux"])
            .expect("`--os linux` must parse");
        assert_eq!(parsed.args.os, Some(OperatingSystem::Linux));
        assert_eq!(
            crate::browser_guest::guest_dispatch_target(parsed.args.os),
            crate::browser_guest::guest_dispatch_target(Some(OperatingSystem::Linux)),
            "dispatch decision must be derived solely from --os vs host OS"
        );

        // `--os <host>` and no `--os` route to the local path (dispatch=None).
        let host = crate::browser_guest::host_operating_system();
        let host_str = match host {
            OperatingSystem::Linux => "linux",
            OperatingSystem::Macos => "macos",
            OperatingSystem::Windows => "windows",
        };
        let parsed_host =
            Wrapper::try_parse_from(["run-script", "script.js", "--os", host_str]).unwrap();
        assert_eq!(
            crate::browser_guest::guest_dispatch_target(parsed_host.args.os),
            None,
            "--os equal to the host OS must run locally"
        );

        let parsed_none = Wrapper::try_parse_from(["run-script", "script.js"]).unwrap();
        assert_eq!(parsed_none.args.os, None);
        assert_eq!(
            crate::browser_guest::guest_dispatch_target(parsed_none.args.os),
            None,
            "omitted --os must run locally"
        );

        // `--label` is accepted alongside `--os`.
        let parsed_label = Wrapper::try_parse_from([
            "run-script",
            "script.js",
            "--os",
            "linux",
            "--label",
            "my-guest",
        ])
        .expect("`--label` must parse");
        assert_eq!(parsed_label.args.label.as_deref(), Some("my-guest"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn browser_registration_timeout_has_load_tolerant_default() {
        let mut log = TestLog::new("browser_registration_timeout_has_load_tolerant_default");
        let default = browser_registration_timeout_from(None).expect("default timeout");
        let configured = browser_registration_timeout_from(Some("45")).expect("custom timeout");
        let zero = browser_registration_timeout_from(Some("0")).expect_err("zero must fail");
        log.record(format!(
            "default={default:?} configured={configured:?} zero={zero:#}"
        ));

        assert_eq!(
            default,
            Duration::from_secs(DEFAULT_BROWSER_REGISTRATION_TIMEOUT_SECS),
            "browser startup must retain the workspace-load budget; {}",
            log.failure_context()
        );
        assert_eq!(configured, Duration::from_secs(45));
        assert!(
            zero.to_string().contains("must be greater than zero"),
            "unexpected validation error: {zero:#}; {}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn doctor_canary_start_url_uses_supported_navigation_scheme() {
        let mut log = TestLog::new("doctor_canary_start_url_uses_supported_navigation_scheme");
        log.record(format!("start_url={DOCTOR_CANARY_START_URL}"));

        assert_eq!(
            DOCTOR_CANARY_START_URL,
            "about:blank",
            "browser doctor canary must use a sessionOpen-supported navigation URL; {}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_screenshot_output_rejects_empty_file() {
        let mut log = TestLog::new("validate_screenshot_output_rejects_empty_file");
        let tempdir = tempfile::tempdir().expect("tempdir");
        let path = tempdir.path().join("empty.png");
        fs::write(&path, []).expect("write empty screenshot");
        log.record(format!("path={}", path.display()));

        let error = validate_screenshot_output(&path, false).expect_err("empty file should fail");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("screenshot artifact is empty"),
            "unexpected error: {error:#}; {}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_screenshot_output_rejects_non_png_file() {
        let mut log = TestLog::new("validate_screenshot_output_rejects_non_png_file");
        let tempdir = tempfile::tempdir().expect("tempdir");
        let path = tempdir.path().join("not-a-png.png");
        fs::write(&path, b"not a png").expect("write malformed screenshot");
        log.record(format!("path={}", path.display()));

        let error = validate_screenshot_output(&path, false).expect_err("non-PNG file should fail");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("validating screenshot artifact"),
            "unexpected error: {error:#}; {}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_screenshot_output_rejects_zero_dimensions() {
        let mut log = TestLog::new("validate_screenshot_output_rejects_zero_dimensions");
        let tempdir = tempfile::tempdir().expect("tempdir");
        let path = tempdir.path().join("zero.png");
        fs::write(&path, png_header_with_dimensions(0, 900)).expect("write zero-width screenshot");
        log.record(format!("path={}", path.display()));

        let error = validate_screenshot_output(&path, false)
            .expect_err("zero dimensions should fail validation");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("invalid dimensions"),
            "unexpected error: {error:#}; {}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_screenshot_output_rejects_waited_single_color_png() {
        let mut log = TestLog::new("validate_screenshot_output_rejects_waited_single_color_png");
        let tempdir = tempfile::tempdir().expect("tempdir");
        let path = tempdir.path().join("single-color.png");
        fs::write(&path, png_rgba_2x1([[24, 24, 24, 255], [24, 24, 24, 255]]))
            .expect("write single-color screenshot");
        log.record(format!("path={}", path.display()));

        let error = validate_screenshot_output(&path, true)
            .expect_err("waited single-color screenshot should fail");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("single-color"),
            "unexpected error: {error:#}; {}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_screenshot_output_accepts_waited_varied_png() {
        let mut log = TestLog::new("validate_screenshot_output_accepts_waited_varied_png");
        let tempdir = tempfile::tempdir().expect("tempdir");
        let path = tempdir.path().join("varied.png");
        fs::write(
            &path,
            png_rgba_2x1([[24, 24, 24, 255], [240, 240, 240, 255]]),
        )
        .expect("write varied screenshot");
        log.record(format!("path={}", path.display()));

        let dimensions =
            validate_screenshot_output(&path, true).expect("varied screenshot should pass");
        log.record(format!("dimensions={dimensions:?}"));

        assert_eq!(dimensions, (2, 1), "{}", log.failure_context());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn browser_viewport_parses_mobile_dimensions() {
        let mut log = TestLog::new("browser_viewport_parses_mobile_dimensions");

        let viewport: BrowserViewport = "390x844".parse().expect("parse mobile viewport");
        log.record(format!("viewport={viewport:?}"));

        assert_eq!(
            viewport,
            BrowserViewport {
                width: 390,
                height: 844,
            },
            "{}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn browser_viewport_rejects_invalid_dimensions() {
        let mut log = TestLog::new("browser_viewport_rejects_invalid_dimensions");

        for raw in ["390", "0x844", "390x0", "8193x844", "390xabc"] {
            let error =
                raw.parse::<BrowserViewport>().expect_err("invalid viewport should be rejected");
            log.record(format!("raw={raw} error={error}"));
            assert!(
                error.contains("--viewport-size"),
                "unexpected error for {raw}: {error}; {}",
                log.failure_context()
            );
        }
    }

    /// A sign-in run's session stays within the host's session limit and
    /// keeps its page open past it; nothing else changes.
    #[test]
    fn a_sign_in_session_keeps_its_page_open_within_the_host_limit() {
        let mut log = TestLog::new("a_sign_in_session_keeps_its_page_open_within_the_host_limit");
        let viewport = BrowserViewport::default();
        for (secs, expected) in [(1800, 300_000), (300, 300_000), (60, 60_000)] {
            let mut options =
                electron_browser_session_options(Duration::from_secs(secs), viewport, false, None);
            let before = options.clone();
            person_sign_in_session_options(&mut options);
            log.record(format!("{secs}s: {options}"));
            assert_eq!(options["timeout"], expected, "{}", log.failure_context());
            assert_eq!(options["keepOpen"], true, "{}", log.failure_context());
            assert_eq!(
                options["headless"],
                before["headless"],
                "{}",
                log.failure_context()
            );
            assert_eq!(
                options["startUrl"],
                before["startUrl"],
                "{}",
                log.failure_context()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn electron_browser_session_options_uses_requested_viewport() {
        let mut log = TestLog::new("electron_browser_session_options_uses_requested_viewport");

        let options = electron_browser_session_options(
            Duration::from_millis(1234),
            BrowserViewport {
                width: 390,
                height: 844,
            },
            false,
            None,
        );
        log.record(serde_json::to_string(&options).expect("serialize options"));

        assert_eq!(
            options["width"].as_u64(),
            Some(390),
            "{}",
            log.failure_context()
        );
        assert_eq!(
            options["height"].as_u64(),
            Some(844),
            "{}",
            log.failure_context()
        );
        assert_eq!(
            options["timeout"].as_u64(),
            Some(1234),
            "{}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn packaged_wait_for_uses_browser_selector_wait_for_css() {
        let mut log = TestLog::new("packaged_wait_for_uses_browser_selector_wait_for_css");

        let script = packaged_wait_for(Some("#task-card"), Duration::from_secs(5))
            .expect("package CSS wait script");
        log.record(&script);

        assert!(
            script.contains("browser.waitFor"),
            "CSS selectors should use browser.waitFor; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("\"#task-card\""),
            "CSS selector should be string-escaped; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("state: \"visible\""),
            "CSS selector waits should require visual readiness; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("timeout: 5000"),
            "CSS selector waits should use the command timeout budget; {} script={script}",
            log.failure_context()
        );
        assert!(
            !script.contains("browser.evaluate"),
            "CSS selectors should not use the text wait path; {} script={script}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn packaged_wait_for_text_selector_uses_text_polling() {
        let mut log = TestLog::new("packaged_wait_for_text_selector_uses_text_polling");

        let script = packaged_wait_for(Some("text=Agent Harbor"), Duration::from_secs(7))
            .expect("package text wait script");
        log.record(&script);

        assert!(
            script.contains("browser.waitForText"),
            "text selectors should use first-class text polling; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("\"Agent Harbor\""),
            "text selector should preserve the literal needle; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("7000"),
            "text selector should use the command timeout budget; {} script={script}",
            log.failure_context()
        );
        assert!(
            !script.contains("browser.evaluate"),
            "text selectors should not inject a long page-side polling promise; {} script={script}",
            log.failure_context()
        );
        assert!(
            !script.contains("browser.waitFor(\"text=Agent Harbor\")"),
            "text selectors must not be passed to querySelector-backed waitFor; {} script={script}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn screenshot_command_script_scrolls_css_wait_target_before_viewport_capture() {
        let mut log = TestLog::new(
            "screenshot_command_script_scrolls_css_wait_target_before_viewport_capture",
        );

        let script = screenshot_command_script(
            Some("http://127.0.0.1:3122/tasks/task-1"),
            Duration::from_secs(9),
            Some("[data-testid=user-content-long-summary]"),
            "task.png",
            false,
        )
        .expect("build waited screenshot script");
        log.record(&script);

        assert!(
            script.contains("browser.waitFor"),
            "waited screenshots should preserve the selector wait; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("scrollIntoView"),
            "viewport screenshots should bring the waited selector into frame; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("requestAnimationFrame(() => requestAnimationFrame(resolve))"),
            "waited screenshots should wait for the page to paint after the DOM wait; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("setTimeout(resolve, settleMs)") && script.contains("}, 1000);"),
            "waited screenshots should allow the visible page to paint; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("preferPlaywright: true"),
            "waited screenshots should capture the settled page after the DOM wait; {} script={script}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn screenshot_command_script_does_not_scroll_text_wait_target() {
        let mut log = TestLog::new("screenshot_command_script_does_not_scroll_text_wait_target");

        let script = screenshot_command_script(
            Some("http://127.0.0.1:3122/tasks/task-1"),
            Duration::from_secs(9),
            Some("text=Curated-Backlog"),
            "task.png",
            false,
        )
        .expect("build text-waited screenshot script");
        log.record(&script);

        assert!(
            script.contains("browser.waitForText"),
            "text waits should use text polling; {} script={script}",
            log.failure_context()
        );
        assert!(
            !script.contains("scrollIntoView"),
            "text waits do not identify a single element to scroll; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("preferPlaywright: true"),
            "waited screenshots should capture the settled page after the wait; {} script={script}",
            log.failure_context()
        );
        assert!(
            script.contains("requestAnimationFrame(() => requestAnimationFrame(resolve))"),
            "text-waited screenshots should wait for a settled paint; {} script={script}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn screenshot_command_script_keeps_default_paint_path_without_wait_condition() {
        let mut log = TestLog::new(
            "screenshot_command_script_keeps_default_paint_path_without_wait_condition",
        );

        let script = screenshot_command_script(
            Some("http://127.0.0.1:3122/tasks/task-1"),
            Duration::from_secs(9),
            None,
            "task.png",
            false,
        )
        .expect("build plain screenshot script");
        log.record(&script);

        assert!(
            script.contains("preferPlaywright: false"),
            "plain screenshots should keep the existing offscreen paint path; {} script={script}",
            log.failure_context()
        );
        assert!(
            !script.contains("browser.waitForText"),
            "plain screenshots should not add wait logic; {} script={script}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn electron_ready_timeout_maps_to_timeout_execution() {
        let mut log = TestLog::new("electron_ready_timeout_maps_to_timeout_execution");
        let error = anyhow::anyhow!(crate::cloud_coding::ELECTRON_READY_TIMEOUT_MESSAGE)
            .context("waiting for Electron readiness");

        let execution = electron_ready_timeout_execution(&error, Duration::from_secs(5))
            .expect("readiness deadline should become a typed browser timeout");
        log.record(format!("execution={execution:?}"));

        let error = execution.error.expect("timeout execution should have an error");
        assert_eq!(
            error.code,
            "TIMEOUT",
            "unexpected error code; {}",
            log.failure_context()
        );
        assert!(
            error.message.contains("5s timeout"),
            "timeout message should include the command budget; {} message={}",
            log.failure_context(),
            error.message
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn electron_browser_worker_timeout_returns_timeout_execution() {
        let mut log = TestLog::new("electron_browser_worker_timeout_returns_timeout_execution");
        let (_result_tx, result_rx) = mpsc::channel();
        let (_pid_tx, pid_rx) = mpsc::channel();

        let started = Instant::now();
        let execution =
            receive_electron_browser_worker_result(result_rx, pid_rx, Duration::from_millis(25))
                .expect("worker timeout should return a browser execution envelope");
        let elapsed = started.elapsed();
        log.record(format!("elapsed_ms={}", elapsed.as_millis()));
        log.record(format!("execution={execution:?}"));

        let error = execution.error.expect("timeout execution should have an error");
        assert_eq!(
            error.code,
            "TIMEOUT",
            "unexpected error code; {}",
            log.failure_context()
        );
        assert!(
            error.message.contains("25ms timeout"),
            "timeout message should include the command budget; {} message={}",
            log.failure_context(),
            error.message
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "worker timeout should not hang the CLI; {} elapsed={elapsed:?}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_electron_launcher_accepts_electron_app_local_node_modules() {
        let mut log =
            TestLog::new("validate_electron_launcher_accepts_electron_app_local_node_modules");
        let tempdir = tempfile::tempdir().expect("tempdir");
        let electron_app = tempdir.path().join("electron-app");
        let app_entry = electron_app.join("dist-electron").join("index.js");
        fs::create_dir_all(app_entry.parent().expect("app entry parent"))
            .expect("create app entry parent");
        fs::write(&app_entry, "module.exports = {};").expect("write app entry");

        let binary_name = if cfg!(windows) {
            "electron.exe"
        } else {
            "electron"
        };
        let electron_binary = electron_app
            .join("node_modules")
            .join("electron")
            .join("dist")
            .join(binary_name);
        fs::create_dir_all(electron_binary.parent().expect("electron binary parent"))
            .expect("create electron binary parent");
        fs::write(&electron_binary, "").expect("write electron binary");

        log.record(format!("electron_binary={}", electron_binary.display()));
        log.record(format!("app_entry={}", app_entry.display()));

        assert_eq!(
            app_entry_for_node_modules_electron(&electron_binary),
            Some(app_entry.clone()),
            "electron-app-local node_modules should map to the app root entry; {}",
            log.failure_context()
        );

        let app_bundle_binary = electron_app
            .join("node_modules")
            .join("electron")
            .join("dist")
            .join("Electron.app")
            .join("Contents")
            .join("MacOS")
            .join("Electron");
        fs::create_dir_all(app_bundle_binary.parent().expect("app bundle binary parent"))
            .expect("create app bundle binary parent");
        fs::write(&app_bundle_binary, "").expect("write app bundle binary");

        assert_eq!(
            app_entry_for_node_modules_electron(&app_bundle_binary),
            Some(app_entry.clone()),
            "macOS electron-app-local node_modules should map to the app root entry; {}",
            log.failure_context()
        );

        let config = ah_core::nodejs_interpreter::ElectronLaunchConfig {
            binary_path: electron_binary,
            pre_args: vec![electron_app.to_string_lossy().into_owned()],
        };
        validate_electron_launcher_config(&config).unwrap_or_else(|err| {
            panic!(
                "built electron-app-local node_modules config should validate: {err:#}; {}",
                log.failure_context()
            )
        });

        let app_bundle_config = ah_core::nodejs_interpreter::ElectronLaunchConfig {
            binary_path: app_bundle_binary,
            pre_args: vec![electron_app.to_string_lossy().into_owned()],
        };
        validate_electron_launcher_config(&app_bundle_config).unwrap_or_else(|err| {
            panic!(
                "built macOS electron-app-local node_modules config should validate: {err:#}; {}",
                log.failure_context()
            )
        });
    }

    #[test]
    #[serial_test::parallel(env)]
    fn browser_stdout_line_treats_broken_pipe_as_clean_consumer_close() {
        let mut log = TestLog::new("browser_stdout_line_broken_pipe");
        struct BrokenPipeWriter;

        impl std::io::Write for BrokenPipeWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "consumer closed pipe",
                ))
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let result = write_browser_stdout_line_to(&mut BrokenPipeWriter, "large dom payload");
        log.record(format!("result={result:?}"));

        assert!(
            result.is_ok(),
            "browser DOM/eval output should be pipeline-friendly; {}",
            log.failure_context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn browser_stdout_line_preserves_non_pipe_write_errors() {
        let mut log = TestLog::new("browser_stdout_line_non_pipe_error");
        struct PermissionDeniedWriter;

        impl std::io::Write for PermissionDeniedWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "stdout unavailable",
                ))
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let error = write_browser_stdout_line_to(&mut PermissionDeniedWriter, "payload")
            .expect_err("non-pipe stdout errors must remain visible");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("failed to write browser command output"),
            "unexpected error: {error:#}; {}",
            log.failure_context()
        );
    }

    fn png_header_with_dimensions(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0_u8; 24];
        bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        bytes
    }

    fn png_rgba_2x1(pixels: [[u8; 4]; 2]) -> Vec<u8> {
        use flate2::{Compression, write::ZlibEncoder};

        let mut raw = Vec::with_capacity(1 + pixels.len() * 4);
        raw.push(0);
        for pixel in pixels {
            raw.extend_from_slice(&pixel);
        }

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw).expect("compress PNG test data");
        let compressed = encoder.finish().expect("finish PNG test data");

        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        append_png_chunk(
            &mut png,
            b"IHDR",
            &[
                0, 0, 0, 2, // width
                0, 0, 0, 1, // height
                8, // bit depth
                6, // RGBA
                0, // compression
                0, // filter
                0, // interlace
            ],
        );
        append_png_chunk(&mut png, b"IDAT", &compressed);
        append_png_chunk(&mut png, b"IEND", &[]);
        png
    }

    fn append_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&0_u32.to_be_bytes());
    }
}
