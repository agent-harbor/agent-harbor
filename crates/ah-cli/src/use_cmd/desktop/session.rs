// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared lifecycle and metadata integration for `ah desktop session`.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print user-facing output.

use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::Child;
use std::process::{Command, Stdio};
use std::time::Duration;

use ah_automation_sessions::{
    Entity, EntityKind, NewEntity, ProcessRef, Registry, read_process_info,
};
use ah_domain_types::desktop_session::*;
use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use tokio::time::sleep;
use wait_timeout::ChildExt;

pub(crate) const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 30 * 60;
const MAX_IDLE_TIMEOUT_SECS: u64 = 24 * 60 * 60;
const DEFAULT_SESSION_REGISTRATION_TIMEOUT_SECS: u64 = 30;
const SESSION_REGISTRATION_TIMEOUT_ENV: &str = "AH_DESKTOP_SESSION_REGISTRATION_TIMEOUT_SECS";
pub(crate) const DEFAULT_APPIUM_ENDPOINT: &str = "http://127.0.0.1:4723";
const EXIT_UNAVAILABLE: i32 = 69;

#[derive(Debug, Clone, Args)]
pub struct SessionArgs {
    #[command(subcommand)]
    pub command: SessionCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SessionCommands {
    /// Create a desktop session
    New(NewSessionArgs),
    /// List alive desktop sessions
    List(ListSessionsArgs),
    /// Show one desktop session
    Info(InfoSessionArgs),
    /// Attach the current shell to a session for implicit targeting
    Attach(AttachSessionArgs),
    /// Start a subshell with AH_DESKTOP_SESSION exported
    Shell(ShellSessionArgs),
    /// Kill desktop sessions
    Kill(KillSessionArgs),
    /// Bind platform/fingerprint metadata to a desktop session
    Bind(SessionBindArgs),
    /// Show stored desktop session metadata
    Show(SessionShowArgs),
    /// Restart the session's Appium server, preserving the session identity
    RestartAppium(RestartAppiumArgs),
    /// Start, stop or report this session's remote-view surface. Scoped to the
    /// session id — see `session_remote_view` for why it is not global.
    RemoteView(super::session_remote_view::RemoteViewArgs),
}

impl SessionArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            SessionCommands::New(args) => args.run().await,
            SessionCommands::List(args) => args.run(),
            SessionCommands::Info(args) => args.run(),
            SessionCommands::Attach(args) => args.run(),
            SessionCommands::Shell(args) => args.run(),
            SessionCommands::Kill(args) => args.run(),
            SessionCommands::Bind(args) => args.run().await,
            SessionCommands::Show(args) => args.run().await,
            SessionCommands::RestartAppium(args) => args.run().await,
            SessionCommands::RemoteView(args) => args.run(),
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct NewSessionArgs {
    /// Friendly name for later lookup
    #[arg(long)]
    pub name: Option<String>,

    /// Idle timeout in seconds; 0 disables host-side idle reaping
    #[arg(long, default_value_t = DEFAULT_IDLE_TIMEOUT_SECS)]
    pub idle_timeout: u64,

    /// Start an interactive shell with AH_DESKTOP_SESSION exported
    #[arg(long)]
    pub start_shell: bool,

    /// Emit JSON instead of the bare session ID
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ListSessionsArgs {
    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct InfoSessionArgs {
    /// Session ID or friendly name
    pub id_or_name: String,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct AttachSessionArgs {
    /// Session ID or friendly name
    pub id_or_name: String,
}

#[derive(Debug, Clone, Args)]
pub struct ShellSessionArgs {
    /// Session ID or friendly name
    pub id_or_name: String,
}

#[derive(Debug, Clone, Args)]
pub struct KillSessionArgs {
    /// Session IDs or friendly names
    pub targets: Vec<String>,

    /// Kill all alive desktop sessions
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Clone, Args)]
pub struct InternalSessionHostArgs {
    #[arg(long)]
    pub id: String,

    #[arg(long)]
    pub profile: String,

    #[arg(long)]
    pub idle_timeout: u64,

    #[arg(long)]
    pub owner_pid: u32,

    #[arg(long)]
    pub owner_pid_start_time: u64,

    #[arg(long)]
    pub endpoint: String,

    #[arg(long)]
    pub name: Option<String>,
}

/// `ah desktop session bind` — attach M10 metadata to a session.
#[derive(Debug, Clone, Args)]
pub struct SessionBindArgs {
    /// Session id to bind metadata to.
    #[arg(long)]
    pub session: String,

    /// Third-party platform key, e.g. `imessage`, `signal`, `kakaotalk`,
    /// `whatsapp`.
    #[arg(long)]
    pub platform: String,

    /// Stable account identifier within the platform.
    #[arg(long)]
    pub account: String,

    /// Optional human-readable display name for inbox / UI surfaces.
    #[arg(long)]
    pub display_name: Option<String>,

    /// Opaque identifier of the local OS account hosting the session.
    #[arg(long)]
    pub platform_account: Option<String>,

    /// Locale (BCP-47), e.g. `en-US`. Required when populating fingerprint.
    #[arg(long)]
    pub locale: Option<String>,

    /// IANA timezone identifier, e.g. `America/Los_Angeles`. Required when
    /// populating fingerprint.
    #[arg(long)]
    pub timezone: Option<String>,

    /// Stable hostname suffix used by the desktop session.
    #[arg(long)]
    pub hostname_suffix: Option<String>,

    /// Emit JSON output instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

/// `ah desktop session restart-appium` — replace a session's automation server.
///
/// The public recovery surface for an Appium server that has crashed, been
/// killed, or wedged. It is a *session manager* operation, not a read
/// operation, precisely so that a read can keep failing while the server is
/// down: if reads silently restarted the server, a crash would be invisible and
/// the recovery contract would be untestable.
#[derive(Debug, Clone, Args)]
pub struct RestartAppiumArgs {
    /// Session id or friendly name. Defaults to the resolved session.
    #[arg(long)]
    pub session: Option<String>,

    /// Emit JSON output instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

/// `ah desktop session show` — print stored session metadata.
#[derive(Debug, Clone, Args)]
pub struct SessionShowArgs {
    /// Session id to show metadata for.
    #[arg(long)]
    pub session: String,

    /// Emit raw JSON instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct DesktopTargetSession {
    pub entity: Entity,
    pub created: bool,
    pub backend: DesktopSessionBackend,
    endpoint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopSessionBackend {
    /// An isolated desktop the substrate brings up itself (nested compositor +
    /// private accessibility bus on Linux). The default, because automation
    /// must not disturb the operator's desktop.
    Real,
    /// The desktop session that is already running and logged in.
    ///
    /// Opt-in: automation moves the real cursor, types into whatever holds
    /// focus, and reads the real accessibility tree. This is the only mode
    /// available on macOS, where the window server admits no second GUI login
    /// session for the same user, and it is useful on Linux to avoid standing
    /// up a nested session just to drive an application the operator can see.
    Local,
    /// No desktop at all; fixtures stand in for the tree.
    Mock,
}

impl DesktopSessionBackend {
    pub(crate) fn from_env() -> Self {
        match std::env::var("AH_DESKTOP_SESSION_BACKEND").as_deref() {
            Ok("mock") => Self::Mock,
            Ok("local") => Self::Local,
            // macOS has no way to bootstrap an isolated GUI session, so the
            // local desktop is the only substrate that can work there.
            _ if cfg!(target_os = "macos") => Self::Local,
            _ => Self::Real,
        }
    }

    /// Whether this backend drives the operator's own desktop.
    pub(crate) fn is_local(self) -> bool {
        matches!(self, Self::Local)
    }
}

impl DesktopTargetSession {
    pub(crate) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub(crate) fn is_mock(&self) -> bool {
        self.backend == DesktopSessionBackend::Mock
    }
}

/// Per-session metadata directory. Honors `AH_DESKTOP_SESSION_METADATA_DIR` so
/// nextest can isolate concurrent CLI processes.
pub(crate) fn metadata_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_DESKTOP_SESSION_METADATA_DIR") {
        return PathBuf::from(path);
    }
    std::env::temp_dir().join("ah-desktop-session-metadata")
}

fn metadata_path(session_id: &str) -> PathBuf {
    metadata_dir().join(format!("{session_id}.json"))
}

/// Load a session's metadata file.
pub fn load_metadata(session_id: &str) -> Result<Option<DesktopSession>> {
    let path = metadata_path(session_id);
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path)
        .with_context(|| format!("read desktop session metadata at {}", path.display()))?;
    let session: DesktopSession = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse desktop session metadata at {}", path.display()))?;
    Ok(Some(session))
}

/// Persist a session's metadata. Creates the metadata dir on demand.
pub fn save_metadata(session: &DesktopSession) -> Result<()> {
    let dir = metadata_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create desktop session metadata dir {}", dir.display()))?;
    let path = metadata_path(&session.session_id);
    let bytes =
        serde_json::to_vec_pretty(session).context("serialize desktop session metadata to JSON")?;
    std::fs::write(&path, bytes)
        .with_context(|| format!("write desktop session metadata to {}", path.display()))?;
    Ok(())
}

/// The display server a desktop session's [`DesktopSession::display_handle`]
/// names.
///
/// There is deliberately no "headless" or "none" arm: the absence of a display
/// is represented by `Option::None`, because this type is only ever constructed
/// when the handle named something real. A variant meaning "no display" would
/// be a value a consumer could hand to an environment builder, and there is
/// nothing truthful to declare in that case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionDisplay {
    /// A Wayland compositor's socket, spelled as `WAYLAND_DISPLAY` takes it:
    /// either a bare `wayland-N` name resolved against `XDG_RUNTIME_DIR`, or an
    /// absolute socket path. The Linux substrate publishes the absolute form
    /// (`linux_substrate.rs:316`-`:319`) precisely so a client started by a
    /// different process need not inherit its runtime directory.
    Wayland(String),
    /// An X server's display, spelled as `DISPLAY` takes it —
    /// `[host]:display[.screen]`.
    X11(String),
}

impl SessionDisplay {
    /// Classify a [`DesktopSession::display_handle`] into the display it names,
    /// or `None` when it names no display at all.
    ///
    /// # Why this lives here
    ///
    /// This module is what *writes* the field: `desktop_display_handle` builds
    /// it, and this module authors both sentinels that mean "no display" —
    /// `"unknown-display"` when the Linux substrate had no compositor and
    /// neither `WAYLAND_DISPLAY` nor `DISPLAY` was set, and `"macos-aqua"` for
    /// the Darwin substrate, which names the window server rather than an X or
    /// Wayland display. Every consumer reaches the handle through
    /// [`load_metadata`], so putting the reading rule next to the writing rule
    /// is what keeps there being exactly one. The rule used to be open-coded at
    /// five call sites — `rustdesk_provider`, `convenience` twice, `actions`,
    /// `capture` — which is how they came to disagree in the case below without
    /// anyone noticing.
    ///
    /// Rejecting the sentinels here rather than at each call site is also what
    /// keeps this function total: it cannot be handed a session handle it would
    /// misclassify.
    ///
    /// # The rule, and why it is not "starts with `:`"
    ///
    /// A handle *containing* a colon is an X display; anything else is a
    /// Wayland socket name.
    ///
    /// The five call sites previously tested `starts_with(':')`, which is true
    /// only of a **local** X display (`:0`, `:98`). It is false for every
    /// host-qualified one — and `desktop_display_handle` produces exactly those:
    /// with no managed compositor it falls back to the ambient `DISPLAY`, which
    /// under ssh X-forwarding is `localhost:10.0`. Such a session was then
    /// classified as **Wayland** by all five, so
    /// `convenience::apply_target_environment` declared
    /// `WAYLAND_DISPLAY=localhost:10.0` + `XDG_SESSION_TYPE=wayland` *and
    /// removed `DISPLAY`* — a false declaration that also left the session
    /// unable to launch anything — while `capture` pointed screenshots at a
    /// Wayland socket that does not exist.
    ///
    /// `contains(':')` is the right discriminator rather than a second special
    /// case because the two spellings are disjoint by construction: an X
    /// `DISPLAY` is `[host]:display[.screen]` and so always carries the colon,
    /// while a `WAYLAND_DISPLAY` is either a socket *filename* (`wayland-0`) or
    /// an absolute path to one, neither of which contains a colon in any
    /// spelling this tree produces (`linux_substrate.rs:316`-`:319`).
    pub(crate) fn from_session_handle(handle: &str) -> Option<Self> {
        let handle = handle.trim();
        if handle.is_empty() || handle == "unknown-display" || handle == "macos-aqua" {
            return None;
        }
        if handle.contains(':') {
            Some(Self::X11(handle.to_string()))
        } else {
            Some(Self::Wayland(handle.to_string()))
        }
    }
}

fn apply_bind(args: &SessionBindArgs) -> Result<DesktopSession> {
    let mut session = match load_metadata(&args.session)? {
        Some(session) => session,
        None => DesktopSession {
            session_id: args.session.clone(),
            host_id: String::new(),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: String::new(),
            display_handle: String::new(),
            accessibility_handle: String::new(),
            appium_endpoint: String::new(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: String::new(),
            state: DesktopSessionState::Starting,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        },
    };

    session.platform_bindings.push(DesktopPlatformBinding {
        platform: args.platform.clone(),
        account_identifier: args.account.clone(),
        display_name: args.display_name.clone(),
    });

    if let Some(platform_account) = &args.platform_account {
        session.platform_account = Some(platform_account.clone());
    }

    if args.locale.is_some() || args.timezone.is_some() || args.hostname_suffix.is_some() {
        let locale = args
            .locale
            .clone()
            .ok_or_else(|| anyhow!("--locale is required when populating fingerprint"))?;
        let timezone = args
            .timezone
            .clone()
            .ok_or_else(|| anyhow!("--timezone is required when populating fingerprint"))?;
        session.fingerprint = Some(DesktopFingerprint {
            locale,
            timezone,
            hostname_suffix: args.hostname_suffix.clone(),
        });
    }

    save_metadata(&session)?;
    Ok(session)
}

impl NewSessionArgs {
    async fn run(self) -> Result<()> {
        let created = create_desktop_session(CreateDesktopSessionOptions {
            name: self.name,
            idle_timeout: Duration::from_secs(resolve_requested_idle_timeout(self.idle_timeout)?),
            endpoint: DEFAULT_APPIUM_ENDPOINT.to_string(),
        })
        .await?;

        if self.start_shell {
            print_shell_banner(&created);
            std::process::exit(spawn_session_shell(&created)?);
        }

        if self.json {
            println!("{}", serde_json::to_string_pretty(&entity_json(&created))?);
        } else {
            println!("{}", created.id);
        }
        Ok(())
    }
}

impl ListSessionsArgs {
    fn run(self) -> Result<()> {
        // A session that died without running any of its teardown paths (a
        // SIGKILLed host, a crashed machine) leaves its detached remote-view
        // host running. Sweep those before listing: this is the reachable
        // backstop described on `reap_orphaned_surfaces`.
        let _ = super::session_remote_view::reap_orphaned_surfaces();
        let registry = Registry::open(EntityKind::Desktop)?;
        let mut entities = registry.list()?;
        entities.sort_by(|a, b| a.id.cmp(&b.id));

        if self.json {
            let rows: Vec<Value> = entities.iter().map(entity_json).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "sessions": rows }))?
            );
            return Ok(());
        }

        if entities.is_empty() {
            println!("No desktop sessions found.");
            return Ok(());
        }

        println!("{:<18} {:<18} {:<14} PID", "ID", "NAME", "BACKEND");
        for entity in entities {
            println!(
                "{:<18} {:<18} {:<14} {}",
                entity.id,
                entity.name.as_deref().unwrap_or("-"),
                backend_from_entity(&entity),
                entity.pid
            );
        }
        Ok(())
    }
}

impl InfoSessionArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let entity = match registry.get(&self.id_or_name)? {
            Some(entity) => entity,
            None => exit_session_not_found(&self.id_or_name),
        };

        if self.json {
            println!("{}", serde_json::to_string_pretty(&entity_json(&entity))?);
        } else {
            println!("ID:        {}", entity.id);
            println!("Name:      {}", entity.name.as_deref().unwrap_or("-"));
            println!("Backend:   {}", backend_from_entity(&entity));
            println!("PID:       {}", entity.pid);
            println!("Idle:      {}s", entity.idle_timeout_seconds);
            println!(
                "Endpoint:  {}",
                endpoint_from_entity(&entity, DEFAULT_APPIUM_ENDPOINT)
            );
            println!("State:     lifecycle-ready");
        }
        Ok(())
    }
}

impl AttachSessionArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let owner = owner_process_ref()?;
        let entity = match registry.attach(&self.id_or_name, owner) {
            Ok(entity) => entity,
            Err(ah_automation_sessions::Error::NotFound(_)) => {
                exit_session_not_found(&self.id_or_name)
            }
            Err(err) => return Err(err.into()),
        };
        println!(
            "Attached ah desktop session: {}",
            display_entity_name(&entity)
        );
        Ok(())
    }
}

impl ShellSessionArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let entity = match registry.get(&self.id_or_name)? {
            Some(entity) => entity,
            None => exit_session_not_found(&self.id_or_name),
        };
        print_shell_banner(&entity);
        std::process::exit(spawn_session_shell(&entity)?);
    }
}

impl KillSessionArgs {
    fn run(self) -> Result<()> {
        if (self.all && !self.targets.is_empty()) || (!self.all && self.targets.is_empty()) {
            bail!("pass at least one session ID/name, or use --all");
        }

        let registry = Registry::open(EntityKind::Desktop)?;
        let targets = if self.all {
            registry.list()?.into_iter().map(|entity| entity.id).collect()
        } else {
            self.targets
        };

        for target in targets {
            kill_one(&registry, &target)?;
        }
        // Same backstop as `list`: a surface whose session died without
        // running a teardown path is unreachable through `remote-view stop`
        // (which resolves `--session` against the desktop registry), so the
        // operator clearing out sessions is the natural moment to reap it.
        let _ = super::session_remote_view::reap_orphaned_surfaces();
        Ok(())
    }
}

impl SessionBindArgs {
    pub async fn run(self) -> Result<()> {
        let session = apply_bind(&self)?;
        if self.json {
            let output = serde_json::to_string_pretty(&session)?;
            println!("{output}");
        } else {
            println!(
                "Bound platform {} (account: {}) to session {}",
                self.platform, self.account, self.session
            );
            if let Some(platform_account) = &session.platform_account {
                println!("  platform_account: {platform_account}");
            }
            println!("  bindings: {}", session.platform_bindings.len());
            if let Some(fingerprint) = &session.fingerprint {
                println!(
                    "  fingerprint: locale={}, timezone={}{}",
                    fingerprint.locale,
                    fingerprint.timezone,
                    fingerprint
                        .hostname_suffix
                        .as_deref()
                        .map(|suffix| format!(", hostname_suffix={suffix}"))
                        .unwrap_or_default()
                );
            }
        }
        Ok(())
    }
}

impl RestartAppiumArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &self;
            bail!(
                "the session's automation server is owned by the desktop lifecycle host on \
                 this platform; restart the session instead"
            )
        }

        #[cfg(target_os = "macos")]
        {
            let target =
                resolve_existing_target_session(self.session.as_deref(), DEFAULT_APPIUM_ENDPOINT)?;
            let session_id = target.entity.id.clone();
            let endpoint = target.endpoint().to_string();

            let previous = super::macos_appium::load_record(&session_id);
            let log_path = macos_appium_log_path(&session_id);
            let record =
                super::macos_appium::restart_server(&session_id, &endpoint, &log_path).await?;

            // The session identity is what recovery must preserve; assert it
            // here rather than trusting the call above, so a regression that
            // rebound the session to a new id cannot pass silently.
            if let Some(mut metadata) = load_metadata(&session_id)? {
                debug_assert_eq!(metadata.session_id, session_id);
                metadata.appium_endpoint = endpoint.clone();
                metadata.state = DesktopSessionState::Ready;
                save_metadata(&metadata)?;
            }

            if self.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "sessionId": session_id,
                        "endpoint": endpoint,
                        "previousPid": previous.as_ref().map(|r| r.pid),
                        "pid": record.pid,
                        "restartCount": record.restart_count,
                        "log": log_path.display().to_string(),
                    }))?
                );
            } else {
                println!(
                    "Restarted Appium for desktop session {session_id} at {endpoint} \
                     (pid {} -> {}, restart #{})",
                    previous
                        .as_ref()
                        .map(|r| r.pid.to_string())
                        .unwrap_or_else(|| "none".to_string()),
                    record.pid,
                    record.restart_count,
                );
            }
            Ok(())
        }
    }
}

/// Where a macOS session's Appium server writes its log.
#[cfg(target_os = "macos")]
pub(crate) fn macos_appium_log_path(session_id: &str) -> PathBuf {
    desktop_session_artifacts_dir(session_id).join("appium.log")
}

impl SessionShowArgs {
    pub async fn run(self) -> Result<()> {
        match load_metadata(&self.session)? {
            Some(session) => {
                if self.json {
                    let output = serde_json::to_string_pretty(&session)?;
                    println!("{output}");
                } else {
                    println!("Session: {}", session.session_id);
                    println!("State:   {:?}", session.state);
                    if let Some(platform_account) = &session.platform_account {
                        println!("Platform account: {platform_account}");
                    }
                    if session.platform_bindings.is_empty() {
                        println!("Platform bindings: (none)");
                    } else {
                        println!("Platform bindings:");
                        for (index, binding) in session.platform_bindings.iter().enumerate() {
                            print!(
                                "  [{index}] {} -> {}",
                                binding.platform, binding.account_identifier
                            );
                            if let Some(display_name) = &binding.display_name {
                                print!(" ({display_name})");
                            }
                            println!();
                        }
                    }
                    if let Some(fingerprint) = &session.fingerprint {
                        println!(
                            "Fingerprint: locale={}, timezone={}{}",
                            fingerprint.locale,
                            fingerprint.timezone,
                            fingerprint
                                .hostname_suffix
                                .as_deref()
                                .map(|suffix| format!(", hostname_suffix={suffix}"))
                                .unwrap_or_default()
                        );
                    } else {
                        println!("Fingerprint: (none)");
                    }
                }
                Ok(())
            }
            None => {
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "error": "no metadata stored for session",
                            "session_id": self.session,
                        }))?
                    );
                    Ok(())
                } else {
                    bail!("No metadata stored for session {}", self.session)
                }
            }
        }
    }
}

impl InternalSessionHostArgs {
    pub async fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let backend = DesktopSessionBackend::from_env();

        #[cfg(target_os = "linux")]
        let mut substrate = None;
        #[cfg(target_os = "linux")]
        if backend == DesktopSessionBackend::Real {
            substrate = Some(super::linux_substrate::LinuxSubstrate::bootstrap()?);
        }
        #[cfg(target_os = "linux")]
        if backend.is_local() {
            // Local mode deliberately skips the nested compositor and private
            // bus: the point is to attach to the desktop the operator is
            // already looking at, using their WAYLAND_DISPLAY/DISPLAY and
            // session AT-SPI bus.
            eprintln!(
                "warning: desktop session {} attaches to your LOCAL desktop; \
                 automation will move the real cursor and type into the focused window",
                self.id
            );
            substrate = Some(super::linux_substrate::LinuxSubstrate::attach_local()?);
        }
        #[cfg(not(target_os = "linux"))]
        if backend == DesktopSessionBackend::Real {
            bail!(
                "an isolated desktop session cannot be created on this platform; \
                 use the local desktop with AH_DESKTOP_SESSION_BACKEND=local \
                 (the default on macOS) or a mock session for tests"
            );
        }

        // macOS: the session owns an Appium Mac2 server.
        //
        // The Linux branch below starts the AT-SPI WebDriver for the same
        // reason — on each platform the session's automation endpoint is what
        // makes the session usable, and it has to exist before the session is
        // registered as Ready. The macOS server is detached rather than held as
        // a child handle, because `ah desktop session restart-appium` runs in a
        // different process and must be able to replace it.
        #[cfg(target_os = "macos")]
        if backend.is_local() {
            eprintln!(
                "warning: desktop session {} attaches to your LOCAL macOS login session; \
                 automation will move the real cursor and type into the focused window",
                self.id
            );
            let artifacts_dir = desktop_session_artifacts_dir(&self.id);
            std::fs::create_dir_all(&artifacts_dir).with_context(|| {
                format!("create desktop artifacts dir {}", artifacts_dir.display())
            })?;
            super::macos_appium::start_server(
                &self.id,
                &self.endpoint,
                0,
                &macos_appium_log_path(&self.id),
            )
            .await?;

            let metadata = DesktopSession {
                session_id: self.id.clone(),
                host_id: gethostname::gethostname().to_string_lossy().to_string(),
                // macOS admits no second GUI login session for the same user,
                // so a macOS desktop session is always the current user's.
                execution_mode: ExecutionMode::CurrentUser,
                owner_account: std::env::var("USER").unwrap_or_else(|_| "agent".to_string()),
                display_handle: "macos-aqua".to_string(),
                accessibility_handle: "macos-axuielement".to_string(),
                appium_endpoint: self.endpoint.clone(),
                remote_view: RemoteView {
                    provider: "rustdesk".to_string(),
                    state: RemoteViewState::Stopped,
                },
                artifacts_dir: artifacts_dir.display().to_string(),
                state: DesktopSessionState::Ready,
                platform_account: None,
                platform_bindings: Vec::new(),
                fingerprint: None,
            };
            if let Err(error) = save_metadata(&metadata) {
                super::macos_appium::stop_server(&self.id);
                return Err(error);
            }
        }

        let self_ref = self_process_ref()?;
        #[cfg(target_os = "linux")]
        // Local mode needs the AT-SPI WebDriver just as much as an isolated
        // session does: on Linux it is how the accessibility tree is read. The
        // only difference is which display and bus it binds to.
        let mut webdriver = if matches!(
            backend,
            DesktopSessionBackend::Real | DesktopSessionBackend::Local
        ) {
            let artifacts_dir = desktop_session_artifacts_dir(&self.id);
            std::fs::create_dir_all(&artifacts_dir).with_context(|| {
                format!("create desktop artifacts dir {}", artifacts_dir.display())
            })?;
            let child =
                spawn_linux_atspi_webdriver(&self.endpoint, substrate.as_ref(), &artifacts_dir)?;
            if let Err(error) = wait_for_webdriver_endpoint(&self.endpoint, Duration::from_secs(15))
            {
                let mut child = child;
                terminate_managed_child(&mut child, "AT-SPI WebDriver");
                return Err(error).with_context(|| {
                    format!(
                        "AT-SPI WebDriver endpoint did not become ready for desktop session {}",
                        self.id
                    )
                });
            }
            let metadata = DesktopSession {
                session_id: self.id.clone(),
                host_id: gethostname::gethostname().to_string_lossy().to_string(),
                execution_mode: if backend.is_local() {
                    // Local sessions run against the operator's own desktop.
                    ExecutionMode::CurrentUser
                } else {
                    ExecutionMode::IsolatedExecutorSession
                },
                owner_account: std::env::var("USER").unwrap_or_else(|_| "agent".to_string()),
                display_handle: desktop_display_handle(substrate.as_ref()),
                accessibility_handle: desktop_accessibility_handle(substrate.as_ref()),
                appium_endpoint: self.endpoint.clone(),
                remote_view: RemoteView {
                    provider: "rustdesk".to_string(),
                    state: RemoteViewState::Stopped,
                },
                artifacts_dir: artifacts_dir.display().to_string(),
                state: DesktopSessionState::Ready,
                platform_account: None,
                platform_bindings: Vec::new(),
                fingerprint: None,
            };
            if let Err(error) = save_metadata(&metadata) {
                let mut child = child;
                terminate_managed_child(&mut child, "AT-SPI WebDriver");
                return Err(error);
            }
            Some(child)
        } else {
            None
        };

        let entity = match registry.register(NewEntity {
            id: self.id.clone(),
            name: self.name,
            profile: self.profile,
            pid: self_ref.pid,
            pid_start_time: self_ref.start_time,
            owner_pid: self.owner_pid,
            owner_pid_start_time: self.owner_pid_start_time,
            rpc_endpoint: Some(rpc_endpoint_for_backend(backend, &self.endpoint)),
            idle_timeout: Duration::from_secs(self.idle_timeout),
        }) {
            Ok(entity) => entity,
            Err(error) => {
                #[cfg(target_os = "linux")]
                if let Some(child) = webdriver.as_mut() {
                    terminate_managed_child(child, "AT-SPI WebDriver");
                }
                #[cfg(target_os = "macos")]
                super::macos_appium::stop_server(&self.id);
                let _ = std::fs::remove_file(metadata_path(&self.id));
                return Err(error.into());
            }
        };

        #[cfg(unix)]
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .context("install desktop lifecycle SIGTERM handler")?;

        loop {
            #[cfg(unix)]
            let terminating = tokio::select! {
                _ = sleep(Duration::from_millis(250)) => false,
                _ = sigterm.recv() => true,
            };
            #[cfg(not(unix))]
            let terminating = {
                sleep(Duration::from_millis(250)).await;
                false
            };
            if terminating {
                let _ = registry.remove(&entity.id);
                break;
            }
            let entity = match registry.get(&entity.id)? {
                Some(entity) => entity,
                None => break,
            };
            if should_reap(&entity) {
                let _ = registry.remove(&entity.id);
                break;
            }
        }
        // Every way out of the loop above ends this session — SIGTERM, the
        // idle reaper, and an externally removed registry entry alike — so the
        // session's remote-view surface ends here too. Like the macOS Appium
        // server below, the host was detached on purpose and nothing reaps it
        // implicitly.
        teardown_session_remote_view(&self.id);
        #[cfg(target_os = "linux")]
        if let Some(child) = webdriver.as_mut() {
            terminate_managed_child(child, "AT-SPI WebDriver");
        }
        // The macOS server was detached on purpose, so nothing reaps it
        // implicitly when this host exits; the session that started it is the
        // one that has to stop it.
        #[cfg(target_os = "macos")]
        super::macos_appium::stop_server(&self.id);
        let _ = std::fs::remove_file(metadata_path(&self.id));
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CreateDesktopSessionOptions {
    pub name: Option<String>,
    pub idle_timeout: Duration,
    pub endpoint: String,
}

fn resolve_session_endpoint(requested: &str) -> Result<String> {
    if requested != DEFAULT_APPIUM_ENDPOINT {
        return Ok(requested.to_string());
    }
    let backend = DesktopSessionBackend::from_env();
    // An isolated Linux session always gets its own port. So does a macOS
    // local session: it owns an Appium server process of its own, and two
    // concurrent sessions sharing the default 4723 would silently drive each
    // other's automation. Linux local sessions keep the historical default,
    // since there the WebDriver binds to the operator's existing desktop.
    let needs_private_port =
        backend == DesktopSessionBackend::Real || (cfg!(target_os = "macos") && backend.is_local());
    if !needs_private_port {
        return Ok(requested.to_string());
    }
    allocate_loopback_endpoint()
}

fn allocate_loopback_endpoint() -> Result<String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .context("allocating desktop WebDriver loopback port")?;
    let port = listener
        .local_addr()
        .context("reading allocated desktop WebDriver port")?
        .port();
    drop(listener);
    Ok(format!("http://127.0.0.1:{port}"))
}

fn endpoint_host_port(endpoint: &str) -> Result<(String, u16)> {
    let url = url::Url::parse(endpoint)
        .with_context(|| format!("parse desktop WebDriver endpoint {endpoint}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("desktop WebDriver endpoint is missing a host: {endpoint}"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("desktop WebDriver endpoint is missing a port: {endpoint}"))?;
    Ok((host.to_string(), port))
}

#[cfg(target_os = "linux")]
fn wait_for_webdriver_endpoint(endpoint: &str, timeout: Duration) -> Result<()> {
    let (host, port) = endpoint_host_port(endpoint)?;
    let addr = format!("{host}:{port}");
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if std::net::TcpStream::connect_timeout(
            &addr.parse().with_context(|| format!("parse socket address {addr}"))?,
            Duration::from_millis(250),
        )
        .is_ok()
        {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            bail!("timed out waiting for desktop WebDriver endpoint {endpoint}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn desktop_session_artifacts_dir(session_id: &str) -> PathBuf {
    std::env::temp_dir().join("ah-desktop-artifacts").join(session_id)
}

#[cfg(target_os = "linux")]
pub(crate) fn sway_ipc_socket_for_entity(entity: &Entity) -> Option<PathBuf> {
    let mut runtime_dirs = Vec::new();
    if let Ok(Some(metadata)) = load_metadata(&entity.id) {
        let display = PathBuf::from(metadata.display_handle);
        if display.is_absolute() {
            if let Some(parent) = display.parent() {
                runtime_dirs.push(parent.to_path_buf());
            }
        }
    }
    let host_runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).or_else(|| {
        let uid = unsafe { libc::getuid() };
        let fallback = PathBuf::from(format!("/run/user/{uid}"));
        fallback.is_dir().then_some(fallback)
    });
    if let Some(host_runtime_dir) = host_runtime_dir {
        if !runtime_dirs.contains(&host_runtime_dir) {
            runtime_dirs.push(host_runtime_dir);
        }
    }
    let prefix = format!("ah-cu-{}-", entity.pid);

    runtime_dirs.into_iter().find_map(|runtime_dir| {
        std::fs::read_dir(runtime_dir)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let file_name = entry.file_name();
                let file_name = file_name.to_string_lossy();
                (file_name.starts_with(&prefix) && file_name.ends_with("-ipc"))
                    .then_some(entry.path())
            })
            .min()
    })
}

#[cfg(target_os = "linux")]
fn desktop_display_handle(substrate: Option<&super::linux_substrate::LinuxSubstrate>) -> String {
    substrate
        .and_then(|substrate| substrate.wayland_display.clone())
        .or_else(|| std::env::var("WAYLAND_DISPLAY").ok())
        .or_else(|| std::env::var("DISPLAY").ok())
        .unwrap_or_else(|| "unknown-display".to_string())
}

#[cfg(target_os = "linux")]
fn desktop_accessibility_handle(
    substrate: Option<&super::linux_substrate::LinuxSubstrate>,
) -> String {
    substrate
        .and_then(|substrate| substrate.dbus_session_bus_address.clone())
        .or_else(|| std::env::var("DBUS_SESSION_BUS_ADDRESS").ok())
        .unwrap_or_else(|| "unknown-dbus".to_string())
}

#[cfg(target_os = "linux")]
fn spawn_linux_atspi_webdriver(
    endpoint: &str,
    substrate: Option<&super::linux_substrate::LinuxSubstrate>,
    artifacts_dir: &PathBuf,
) -> Result<Child> {
    let (_, port) = endpoint_host_port(endpoint)?;
    let log_path = artifacts_dir.join("webdriver.log");
    let stdout = open_process_log(&log_path)?;
    let stderr = stdout
        .try_clone()
        .with_context(|| format!("clone desktop WebDriver log {}", log_path.display()))?;
    let mut command = Command::new("selenium-webdriver-at-spi-run");
    command
        .arg("sleep")
        .arg("2147483647")
        .env("FLASK_PORT", port.to_string())
        .env("TEST_WITH_KWIN_WAYLAND", "0")
        .env("TEST_WITH_VIDEO_RECORDER", "0")
        .env("TEST_WITH_CLEAN_HOME", "0")
        // Agent Harbor already provisions the private D-Bus/AT-SPI bus in
        // LinuxSubstrate. Prevent the KDE wrapper from re-execing itself under
        // a second dbus-run-session, otherwise applications launched later with
        // the persisted session metadata will be invisible to the WebDriver.
        .env("CUSTOM_BUS", "1")
        .env("APPIUM_ARTIFACT_OUTPUT_PATH", artifacts_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    if let Some(substrate) = substrate {
        substrate.apply_env(&mut command);
    }
    command
        .spawn()
        .context("spawning selenium-webdriver-at-spi-run for desktop session")
}

pub(crate) async fn create_desktop_session(options: CreateDesktopSessionOptions) -> Result<Entity> {
    ensure_unique_name(options.name.as_deref())?;
    let registry = Registry::open(EntityKind::Desktop)?;
    let uuid = uuid::Uuid::now_v7().simple().to_string();
    let id = format!("d-{}", &uuid[..12]);
    let owner = owner_process_ref()?;
    let options = CreateDesktopSessionOptions {
        endpoint: resolve_session_endpoint(&options.endpoint)?,
        ..options
    };

    let (mut host, lifecycle_log_path) = spawn_lifecycle_host(&id, &options, owner)?;
    let deadline = std::time::Instant::now() + desktop_session_registration_timeout()?;
    loop {
        if let Some(entity) = registry.get(&id)? {
            std::mem::forget(host);
            return Ok(entity);
        }
        if let Some(status) = host.try_wait()? {
            terminate_lifecycle_host_process_group(host.id());
            bail!(
                "desktop lifecycle host exited before registration: {status}; log: {}{}",
                lifecycle_log_path.display(),
                format_log_tail(&lifecycle_log_path)
            );
        }
        if std::time::Instant::now() >= deadline {
            terminate_lifecycle_host(&mut host);
            bail!(
                "timed out waiting for desktop session registration {id}; log: {}{}",
                lifecycle_log_path.display(),
                format_log_tail(&lifecycle_log_path)
            );
        }
        sleep(Duration::from_millis(50)).await;
    }
}

pub(crate) fn register_current_process_session(
    name: Option<String>,
    idle_timeout: Duration,
    endpoint: String,
) -> Result<Entity> {
    ensure_unique_name(name.as_deref())?;
    let registry = Registry::open(EntityKind::Desktop)?;
    let uuid = uuid::Uuid::now_v7().simple().to_string();
    let id = format!("d-{}", &uuid[..12]);
    let self_ref = self_process_ref()?;
    let owner = owner_process_ref().unwrap_or(self_ref);
    registry
        .register(NewEntity {
            id,
            name,
            profile: "local".to_string(),
            pid: self_ref.pid,
            pid_start_time: self_ref.start_time,
            owner_pid: owner.pid,
            owner_pid_start_time: owner.start_time,
            rpc_endpoint: Some(rpc_endpoint_for_backend(
                DesktopSessionBackend::from_env(),
                &endpoint,
            )),
            idle_timeout,
        })
        .map_err(Into::into)
}

pub(crate) fn unregister_session(id: &str) {
    if let Ok(registry) = Registry::open(EntityKind::Desktop) {
        let _ = registry.remove(id);
    }
    // The session is over, so its remote-view surface is too.
    teardown_session_remote_view(id);
}

pub(crate) async fn resolve_or_create_target_session(
    explicit: Option<&str>,
    force_new: bool,
    endpoint: &str,
) -> Result<DesktopTargetSession> {
    let registry = Registry::open(EntityKind::Desktop)?;
    let (entity, created) = if force_new {
        let entity = create_desktop_session(CreateDesktopSessionOptions {
            name: None,
            idle_timeout: Duration::from_secs(default_idle_timeout_secs()?),
            endpoint: endpoint.to_string(),
        })
        .await?;
        eprintln!("Created desktop session: {}", entity.id);
        (entity, true)
    } else {
        match resolve_target_session(&registry, explicit)? {
            Some(entity) => (entity, false),
            None => {
                let entity = create_desktop_session(CreateDesktopSessionOptions {
                    name: None,
                    idle_timeout: Duration::from_secs(default_idle_timeout_secs()?),
                    endpoint: endpoint.to_string(),
                })
                .await?;
                (entity, true)
            }
        }
    };
    let entity = registry.touch(&entity.id)?;
    let backend = backend_from_entity_kind(&entity);
    let endpoint = endpoint_from_entity(&entity, endpoint);
    Ok(DesktopTargetSession {
        entity,
        created,
        backend,
        endpoint,
    })
}

pub(crate) fn resolve_existing_target_session(
    explicit: Option<&str>,
    endpoint: &str,
) -> Result<DesktopTargetSession> {
    let registry = Registry::open(EntityKind::Desktop)?;
    let entity = match resolve_target_session(&registry, explicit)? {
        Some(entity) => entity,
        None => {
            eprintln!("No desktop session resolved");
            std::process::exit(EXIT_UNAVAILABLE);
        }
    };
    let entity = registry.touch(&entity.id)?;
    let backend = backend_from_entity_kind(&entity);
    let endpoint = endpoint_from_entity(&entity, endpoint);
    Ok(DesktopTargetSession {
        entity,
        created: false,
        backend,
        endpoint,
    })
}

/// Return a mock tree when the resolved session is a mock one.
///
/// The provider dispatch consults this before any platform work so the command
/// surface stays testable on machines with no desktop. Returns `Ok(None)` when
/// the session is real or local, or when no session exists yet — resolving a
/// session is the caller's job and must not be forced by a mock probe.
pub(crate) async fn mock_tree_if_mock_session(
    explicit: Option<&str>,
    endpoint: &str,
) -> Result<Option<ah_domain_types::desktop_protocol::AccessibilityNode>> {
    if DesktopSessionBackend::from_env() != DesktopSessionBackend::Mock {
        return Ok(None);
    }
    let target = resolve_or_create_target_session(explicit, false, endpoint).await?;
    Ok(target.is_mock().then(|| mock_tree(&target)))
}

pub(crate) fn mock_tree(
    session: &DesktopTargetSession,
) -> ah_domain_types::desktop_protocol::AccessibilityNode {
    ah_domain_types::desktop_protocol::AccessibilityNode {
        path: "/desktop".to_string(),
        role: "desktop".to_string(),
        name: format!("Mock Desktop Session {}", session.entity.id),
        value: None,
        text: None,
        bounds: Some([0.0, 0.0, 1280.0, 900.0]),
        states: vec!["enabled".to_string()],
        actions: Vec::new(),
        children: Vec::new(),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn ensure_managed_sway_keyboard_accepts_input(entity: &Entity) -> Result<()> {
    let Some(socket) = sway_ipc_socket_for_entity(entity) else {
        return Ok(());
    };

    let mut command = Command::new("swaymsg");
    command.arg("-s").arg(&socket).args(["-t", "get_seats"]);
    let output = super::linux_pointer::command_output_with_timeout(
        command,
        &format!("query sway seats through {}", socket.display()),
    )?;
    if !output.status.success() {
        anyhow::bail!(
            "sway seat inspection exited with {}: {}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let seats: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse sway seat inspection from {}: {}",
            socket.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    })?;
    let Some(seats) = seats.as_array() else {
        anyhow::bail!("sway seat inspection did not return an array");
    };
    // Headless Sway sessions intentionally have no physical input devices, so
    // their seat reports zero capabilities even though wtype can inject a
    // virtual keyboard. The managed keyboard path targets seat0 explicitly;
    // its presence is the useful preflight invariant.
    let has_managed_seat = seats
        .iter()
        .any(|seat| seat.get("name").and_then(Value::as_str) == Some("seat0"));
    if has_managed_seat {
        return Ok(());
    }

    anyhow::bail!(
        "managed sway session {} has no seat0; keyboard injection is unavailable",
        entity.id
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn ensure_managed_sway_accepts_input(entity: &Entity) -> Result<()> {
    ensure_managed_sway_keyboard_accepts_input(entity)?;
    let Some(target) = super::linux_pointer::ManagedPointerTarget::discover(entity)? else {
        return Ok(());
    };
    target.probe()
}

fn resolve_target_session(registry: &Registry, explicit: Option<&str>) -> Result<Option<Entity>> {
    if let Some(id_or_name) = explicit {
        return match registry.get(id_or_name)? {
            Some(entity) => Ok(Some(entity)),
            None => {
                eprintln!("Desktop session not found: {id_or_name}");
                std::process::exit(EXIT_UNAVAILABLE);
            }
        };
    }

    if let Ok(value) = std::env::var(EntityKind::Desktop.env_var()) {
        if !value.trim().is_empty() {
            return match registry.get(value.trim())? {
                Some(entity) => Ok(Some(entity)),
                None => {
                    eprintln!(
                        "{} points to a missing desktop session: {}",
                        EntityKind::Desktop.env_var(),
                        value.trim()
                    );
                    std::process::exit(EXIT_UNAVAILABLE);
                }
            };
        }
    }

    Ok(registry.resolve_default(std::process::id(), None)?)
}

fn spawn_lifecycle_host(
    id: &str,
    options: &CreateDesktopSessionOptions,
    owner: ProcessRef,
) -> Result<(std::process::Child, PathBuf)> {
    let exe = std::env::current_exe().context("resolving current ah executable")?;
    let log_path = lifecycle_host_log_path(id);
    let stdout = open_process_log(&log_path)?;
    let stderr = stdout
        .try_clone()
        .with_context(|| format!("clone desktop lifecycle log {}", log_path.display()))?;
    let mut cmd = Command::new(exe);
    cmd.arg("desktop")
        .arg("internal-session-host")
        .arg("--id")
        .arg(id)
        .arg("--profile")
        .arg("local")
        .arg("--idle-timeout")
        .arg(options.idle_timeout.as_secs().to_string())
        .arg("--owner-pid")
        .arg(owner.pid.to_string())
        .arg("--owner-pid-start-time")
        .arg(owner.start_time.to_string())
        .arg("--endpoint")
        .arg(&options.endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    configure_lifecycle_host_process_group(&mut cmd);
    if let Some(name) = options.name.as_deref() {
        cmd.arg("--name").arg(name);
    }
    let child = cmd.spawn().context("spawning desktop lifecycle host")?;
    Ok((child, log_path))
}

fn lifecycle_host_log_path(id: &str) -> PathBuf {
    std::env::temp_dir().join("ah-desktop-lifecycle-logs").join(format!("{id}.log"))
}

fn open_process_log(path: &std::path::Path) -> Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create process log directory {}", parent.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("open process log {}", path.display()))
}

fn format_log_tail(path: &std::path::Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    if bytes.is_empty() {
        return String::new();
    }
    let start = bytes.len().saturating_sub(4096);
    let tail = String::from_utf8_lossy(&bytes[start..]);
    format!("\n--- desktop lifecycle log tail ---\n{tail}")
}

#[cfg(unix)]
fn configure_lifecycle_host_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_lifecycle_host_process_group(_command: &mut Command) {}

fn validate_idle_timeout(value: u64) -> Result<u64> {
    if value > MAX_IDLE_TIMEOUT_SECS {
        bail!("--idle-timeout must be <= {MAX_IDLE_TIMEOUT_SECS} seconds");
    }
    Ok(value)
}

fn resolve_requested_idle_timeout(value: u64) -> Result<u64> {
    if value == DEFAULT_IDLE_TIMEOUT_SECS {
        default_idle_timeout_secs()
    } else {
        validate_idle_timeout(value)
    }
}

fn desktop_session_registration_timeout() -> Result<Duration> {
    let value = std::env::var(SESSION_REGISTRATION_TIMEOUT_ENV)
        .ok()
        .filter(|raw| !raw.trim().is_empty())
        .map(|raw| {
            raw.parse::<u64>().with_context(|| {
                format!("{SESSION_REGISTRATION_TIMEOUT_ENV} must be a positive integer")
            })
        })
        .transpose()?
        .unwrap_or(DEFAULT_SESSION_REGISTRATION_TIMEOUT_SECS);
    if value == 0 {
        bail!("{SESSION_REGISTRATION_TIMEOUT_ENV} must be greater than zero");
    }
    Ok(Duration::from_secs(value))
}

fn default_idle_timeout_secs() -> Result<u64> {
    let value = std::env::var("AH_DESKTOP_TEST_DEFAULT_IDLE_TIMEOUT_SECS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_TIMEOUT_SECS);
    validate_idle_timeout(value)
}

fn ensure_unique_name(name: Option<&str>) -> Result<()> {
    let Some(name) = name else {
        return Ok(());
    };
    let registry = Registry::open(EntityKind::Desktop)?;
    if registry
        .list()?
        .iter()
        .any(|entity| entity.name.as_deref().is_some_and(|entity_name| entity_name == name))
    {
        bail!("desktop session name is already in use: {name}");
    }
    Ok(())
}

fn entity_json(entity: &Entity) -> Value {
    let mut value = serde_json::to_value(entity).expect("entity serializes");
    if let Value::Object(ref mut map) = value {
        map.insert(
            "state".to_string(),
            Value::String("lifecycle-ready".to_string()),
        );
        map.insert(
            "backend".to_string(),
            Value::String(backend_from_entity(entity).to_string()),
        );
        map.insert(
            "endpoint".to_string(),
            Value::String(endpoint_from_entity(entity, DEFAULT_APPIUM_ENDPOINT)),
        );
        map.insert(
            "idle_seconds_remaining".to_string(),
            match seconds_until_reap(entity) {
                Some(seconds) => Value::Number(seconds.into()),
                None => Value::Null,
            },
        );
    }
    value
}

fn should_reap(entity: &Entity) -> bool {
    if entity.idle_timeout_seconds == 0 {
        return false;
    }
    let idle_for = Utc::now()
        .signed_duration_since(entity.last_active_at)
        .to_std()
        .unwrap_or_default();
    idle_for >= Duration::from_secs(entity.idle_timeout_seconds.into())
}

fn seconds_until_reap(entity: &Entity) -> Option<u64> {
    if entity.idle_timeout_seconds == 0 {
        return None;
    }
    let idle_for = Utc::now()
        .signed_duration_since(entity.last_active_at)
        .to_std()
        .unwrap_or_default();
    Some(
        Duration::from_secs(entity.idle_timeout_seconds.into())
            .saturating_sub(idle_for)
            .as_secs(),
    )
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

fn self_process_ref() -> Result<ProcessRef> {
    let pid = std::process::id();
    let info = read_process_info(pid)?.ok_or_else(|| anyhow!("current process is not visible"))?;
    Ok(ProcessRef {
        pid: info.pid,
        start_time: info.start_time,
    })
}

fn rpc_endpoint_for_backend(backend: DesktopSessionBackend, endpoint: &str) -> String {
    match backend {
        DesktopSessionBackend::Real => format!("appium:{endpoint}"),
        DesktopSessionBackend::Local => format!("local:{endpoint}"),
        DesktopSessionBackend::Mock => format!("mock:{endpoint}"),
    }
}

fn backend_from_entity(entity: &Entity) -> &'static str {
    match backend_from_entity_kind(entity) {
        DesktopSessionBackend::Real => "real",
        DesktopSessionBackend::Local => "local",
        DesktopSessionBackend::Mock => "mock",
    }
}

fn backend_from_entity_kind(entity: &Entity) -> DesktopSessionBackend {
    match entity.rpc_endpoint.as_deref() {
        Some(endpoint) if endpoint.starts_with("mock:") => DesktopSessionBackend::Mock,
        Some(endpoint) if endpoint.starts_with("local:") => DesktopSessionBackend::Local,
        _ => DesktopSessionBackend::Real,
    }
}

/// Recover the automation endpoint a session was registered with.
///
/// The registry stores it behind the backend tag `rpc_endpoint_for_backend`
/// wrote, so every tag this codebase can produce has to be strippable here.
/// `local:` used to be missing, which was invisible while local sessions always
/// used the default port and became a real defect once macOS local sessions
/// started allocating one server per session: every command silently fell back
/// to `http://127.0.0.1:4723` instead of the port the session actually owns.
fn endpoint_from_entity(entity: &Entity, fallback: &str) -> String {
    entity
        .rpc_endpoint
        .as_deref()
        .and_then(|endpoint| {
            endpoint
                .strip_prefix("appium:")
                .or_else(|| endpoint.strip_prefix("local:"))
                .or_else(|| endpoint.strip_prefix("mock:"))
        })
        .filter(|endpoint| !endpoint.is_empty())
        .unwrap_or(fallback)
        .to_string()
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
        "Active ah desktop session: {} (idle: {})",
        display_entity_name(entity),
        idle
    );
}

fn spawn_session_shell(entity: &Entity) -> Result<i32> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    let status = Command::new(&shell)
        .arg("-i")
        .env(EntityKind::Desktop.env_var(), &entity.id)
        .status()
        .with_context(|| format!("spawning interactive shell {shell}"))?;
    Ok(status.code().unwrap_or(1))
}

/// Tear down the remote-view surface owned by a desktop session that is ending.
///
/// **Every path that ends a desktop session must call this.** The remote-view
/// host is `setsid()`-detached on purpose — it has to outlive the `ah` process
/// that started it so a later, different `ah` process can stop it — which also
/// puts it in its own process group, where [`terminate_process`]'s group sweep
/// cannot reach it. Nothing else in the tree would ever signal it.
///
/// Skipping it does not merely leak a process. `ah desktop session remote-view
/// stop` resolves `--session` through the desktop session registry, so once the
/// session entry is gone the surviving host is **unstoppable and uninspectable
/// through the CLI** — with a real RustDesk that is a live remote-control
/// surface still serving on the relay with its password. That is precisely the
/// axis `specs/Interactive-Login-Requests.md` guarantees #1/#3 are about: a
/// surface is torn down *through* its owner. The login side honours it in
/// `login_session_cmd.rs` on the request's terminal transition; this is the
/// desktop-session analogue.
///
/// Idempotent, and scoped: it signals only the named session's own host PIDs,
/// so one session's teardown can never reach a sibling's host.
pub(crate) fn teardown_session_remote_view(session_id: &str) {
    if let Err(error) = super::remote_view_registry::teardown(session_id) {
        eprintln!(
            "Warning: failed to tear down the remote view for desktop session {session_id}: {error}"
        );
    }
}

fn kill_one(registry: &Registry, target: &str) -> Result<()> {
    let entity = match registry.get(target)? {
        Some(entity) => entity,
        None => {
            eprintln!("Warning: desktop session not found or already reaped: {target}");
            return Ok(());
        }
    };
    let _ = registry.remove(&entity.id)?;
    // Before the host itself is signalled, and unconditionally: the surface's
    // lifetime is the session's. See `teardown_session_remote_view`.
    teardown_session_remote_view(&entity.id);
    terminate_process(entity.pid);
    Ok(())
}

fn terminate_process(pid: u32) {
    #[cfg(unix)]
    let descendants = descendant_process_refs(pid);

    #[cfg(unix)]
    unsafe {
        // The lifecycle host handles SIGTERM and unwinds WebDriver, AT-SPI,
        // Sway, and D-Bus in dependency order. Give that path a chance before
        // using the process-group fallback for a wedged or foreign host.
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }

    #[cfg(unix)]
    {
        let host_exited = wait_for_pid_exit(pid, Duration::from_secs(5));
        // A host that terminates before installing its signal handler can
        // leave startup children behind. Sweep its detached process group even
        // when the host itself has already exited.
        terminate_lifecycle_host_process_group(pid);
        signal_process_refs(&descendants, libc::SIGTERM);
        let group_exited = wait_for_process_group_exit(pid, Duration::from_secs(2));
        let descendants_exited = wait_for_process_refs_exit(&descendants, Duration::from_secs(2));
        if !host_exited || !group_exited || !descendants_exited {
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
            signal_process_refs(&descendants, libc::SIGKILL);
            let _ = wait_for_process_refs_exit(&descendants, Duration::from_secs(1));
        }
    }

    #[cfg(windows)]
    {
        let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status();
    }
}

fn terminate_lifecycle_host(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        let descendants = descendant_process_refs(pid);
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        let host_exited = matches!(child.wait_timeout(Duration::from_secs(5)), Ok(Some(_)));
        terminate_lifecycle_host_process_group(pid);
        signal_process_refs(&descendants, libc::SIGTERM);
        let group_exited = wait_for_process_group_exit(pid, Duration::from_secs(2));
        let descendants_exited = wait_for_process_refs_exit(&descendants, Duration::from_secs(2));
        if host_exited && group_exited && descendants_exited {
            return;
        }
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
        signal_process_refs(&descendants, libc::SIGKILL);
        let _ = wait_for_process_refs_exit(&descendants, Duration::from_secs(1));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if process_is_gone_or_zombie(pid) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
fn wait_for_process_group_exit(pgid: u32, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let exists = unsafe { libc::kill(-(pgid as libc::pid_t), 0) == 0 };
        if !exists {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(target_os = "linux")]
fn descendant_process_refs(root_pid: u32) -> Vec<ProcessRef> {
    let mut by_parent = std::collections::HashMap::<u32, Vec<ProcessRef>>::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(Some(info)) = read_process_info(pid) else {
            continue;
        };
        by_parent.entry(info.ppid).or_default().push(ProcessRef {
            pid: info.pid,
            start_time: info.start_time,
        });
    }

    let mut descendants = Vec::new();
    let mut parents = vec![root_pid];
    while let Some(parent) = parents.pop() {
        let Some(children) = by_parent.remove(&parent) else {
            continue;
        };
        for child in children {
            parents.push(child.pid);
            descendants.push(child);
            if descendants.len() >= 16_384 {
                tracing::warn!(
                    root_pid,
                    "Managed process tree exceeded cleanup safety bound"
                );
                descendants.reverse();
                return descendants;
            }
        }
    }
    // Signal leaves before their parents so a wrapper cannot orphan a child
    // into a different process group before that child is captured.
    descendants.reverse();
    descendants
}

#[cfg(all(unix, not(target_os = "linux")))]
fn descendant_process_refs(_root_pid: u32) -> Vec<ProcessRef> {
    Vec::new()
}

#[cfg(unix)]
fn process_ref_is_alive(process: ProcessRef) -> bool {
    if process_is_gone_or_zombie(process.pid) {
        return false;
    }
    matches!(
        read_process_info(process.pid),
        Ok(Some(info)) if info.start_time == process.start_time
    )
}

#[cfg(unix)]
fn signal_process_refs(processes: &[ProcessRef], signal: libc::c_int) {
    for process in processes {
        if process_ref_is_alive(*process) {
            unsafe {
                libc::kill(process.pid as libc::pid_t, signal);
            }
        }
    }
}

#[cfg(unix)]
fn wait_for_process_refs_exit(processes: &[ProcessRef], timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if processes.iter().all(|process| !process_ref_is_alive(*process)) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(target_os = "linux")]
fn process_is_gone_or_zombie(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true;
    };
    let Some(command_end) = stat.rfind(')') else {
        return false;
    };
    // `/proc/<pid>/stat` puts the single-byte process state after the final
    // `)` of the command name. A zombie has exited and cannot participate in
    // cleanup; only its parent can reap the remaining process-table record.
    stat.as_bytes().get(command_end + 2) == Some(&b'Z')
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_is_gone_or_zombie(pid: u32) -> bool {
    read_process_info(pid).ok().flatten().is_none()
}

#[cfg(target_os = "linux")]
fn terminate_managed_child(child: &mut Child, label: &str) {
    let descendants = descendant_process_refs(child.id());
    if matches!(child.try_wait(), Ok(Some(_))) {
        signal_process_refs(&descendants, libc::SIGTERM);
        if !wait_for_process_refs_exit(&descendants, Duration::from_secs(2)) {
            signal_process_refs(&descendants, libc::SIGKILL);
        }
        return;
    }
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let child_exited = matches!(child.wait_timeout(Duration::from_secs(5)), Ok(Some(_)));
    signal_process_refs(&descendants, libc::SIGTERM);
    let descendants_exited = wait_for_process_refs_exit(&descendants, Duration::from_secs(2));
    if child_exited && descendants_exited {
        return;
    }
    tracing::warn!(pid = child.id(), %label, "Managed process tree ignored SIGTERM; using SIGKILL");
    signal_process_refs(&descendants, libc::SIGKILL);
    let _ = child.kill();
    let _ = child.wait();
    let _ = wait_for_process_refs_exit(&descendants, Duration::from_secs(1));
}

#[cfg(unix)]
fn terminate_lifecycle_host_process_group(pid: u32) {
    let pgid = pid as libc::pid_t;
    unsafe {
        libc::kill(-pgid, libc::SIGTERM);
    }
}

#[cfg(not(unix))]
fn terminate_lifecycle_host_process_group(_pid: u32) {}

fn exit_session_not_found(target: &str) -> ! {
    eprintln!("Desktop session not found: {target}");
    std::process::exit(EXIT_UNAVAILABLE);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session handle names a display only when it *is* one, and names the
    /// right kind of one.
    ///
    /// This is the whole desktop module's classification rule — the remote-view
    /// provider, `convenience`'s two launch paths, `actions`' `wtype` fallback
    /// and `capture` all read it from here — so every shape the tree can write
    /// into `DesktopSession::display_handle` is pinned in one table.
    ///
    /// Both sentinels that name *no* display must be rejected, because they are
    /// what a session writes when it has none: `"unknown-display"` and
    /// `"macos-aqua"`. Either one classified as a Wayland socket would make a
    /// consumer declare a graphical session that does not exist.
    ///
    /// The host-qualified cases are the ones the previous `starts_with(':')`
    /// rule got wrong, in the direction that matters. `desktop_display_handle`
    /// falls back to the ambient `DISPLAY` when there is no managed compositor,
    /// and under ssh X-forwarding that is `localhost:10.0` — a real, working X
    /// display which all five consumers classified as **Wayland**. The
    /// consequences were not cosmetic: the remote-view host would be told
    /// `WAYLAND_DISPLAY=localhost:10.0` + `XDG_SESSION_TYPE=wayland`, a false
    /// declaration handed to the very gate that admits a viewer; and
    /// `convenience::apply_target_environment` would set that pair *and remove
    /// `DISPLAY`*, so such a session could not launch an application at all.
    #[test]
    fn a_session_handle_names_a_display_only_when_it_is_one() {
        let x11 = |value: &str| Some(SessionDisplay::X11(value.to_string()));
        let wayland = |value: &str| Some(SessionDisplay::Wayland(value.to_string()));

        // Local X displays — `DISPLAY=:N[.S]`.
        assert_eq!(SessionDisplay::from_session_handle(":98"), x11(":98"));
        assert_eq!(SessionDisplay::from_session_handle(":0"), x11(":0"));
        assert_eq!(SessionDisplay::from_session_handle(":0.0"), x11(":0.0"));

        // Host-qualified X displays — `DISPLAY=[host]:N[.S]`. Every one of
        // these is an X display and none of them starts with `:`.
        assert_eq!(
            SessionDisplay::from_session_handle("localhost:10.0"),
            x11("localhost:10.0"),
            "ssh X-forwarding's DISPLAY must not be classified as a Wayland socket"
        );
        assert_eq!(
            SessionDisplay::from_session_handle("host:0.0"),
            x11("host:0.0")
        );
        assert_eq!(
            SessionDisplay::from_session_handle("192.168.1.9:0"),
            x11("192.168.1.9:0")
        );

        // Wayland sockets — a bare name, or the absolute path the Linux
        // substrate publishes. Neither carries a colon.
        assert_eq!(
            SessionDisplay::from_session_handle("wayland-0"),
            wayland("wayland-0")
        );
        assert_eq!(
            SessionDisplay::from_session_handle("  /run/user/1000/ah/wayland-1 \n"),
            wayland("/run/user/1000/ah/wayland-1")
        );

        // The two sentinels, and nothing at all.
        assert_eq!(SessionDisplay::from_session_handle("unknown-display"), None);
        assert_eq!(SessionDisplay::from_session_handle("macos-aqua"), None);
        assert_eq!(SessionDisplay::from_session_handle(""), None);
        assert_eq!(SessionDisplay::from_session_handle("   "), None);
    }

    /// Killing a desktop session must take its remote-view surface with it.
    ///
    /// This asserts the wiring in [`kill_one`] against a **real** detached host
    /// process rather than against registry bookkeeping, because bookkeeping is
    /// not where the defect lived: the host is `setsid()`-detached into its own
    /// process group, so [`terminate_process`]'s group sweep provably cannot
    /// reach it and the explicit [`teardown_session_remote_view`] call is the
    /// only thing that can. Remove that call and this test fails with the host
    /// still running — which is the state that leaves a real RustDesk serving
    /// on the relay with its password, while `remote-view stop --session <id>`
    /// can no longer even resolve the id.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(desktop_remote_view_registry, desktop_session_env)]
    fn killing_a_session_tears_down_its_remote_view_surface() {
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, SessionsDirGuard, child_exited, write_fake_host,
        };
        use ah_domain_types::remote_view::{RemoteViewConfig, RemoteViewProvider};

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = write_fake_host(dir.path());

        // The session host is spawned as a *grandchild* (`sh` backgrounds it
        // and exits), so it is reparented away from this process and is not our
        // zombie to reap — which is what lets `terminate_process`'s own
        // liveness probes answer honestly and promptly.
        let spawned = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("{} >/dev/null 2>&1 & echo $!", fake.display()))
            .output()
            .expect("spawn the fake session host");
        let session_host_pid: u32 = String::from_utf8_lossy(&spawned.stdout)
            .trim()
            .parse()
            .expect("the fake session host PID");
        let session_host_start = read_process_info(session_host_pid)
            .ok()
            .flatten()
            .map(|info| info.start_time)
            .expect("the fake session host process info");

        let registry = Registry::open(EntityKind::Desktop).expect("open the desktop registry");
        registry
            .register(NewEntity {
                id: "d-teardown".to_string(),
                name: None,
                profile: "local".to_string(),
                pid: session_host_pid,
                pid_start_time: session_host_start,
                owner_pid: session_host_pid,
                owner_pid_start_time: session_host_start,
                rpc_endpoint: None,
                idle_timeout: Duration::from_secs(600),
            })
            .expect("register the desktop session");

        let surface = {
            let _bin = RustdeskBinGuard::new(&fake);
            super::super::session_remote_view::start_surface(
                "d-teardown",
                &RemoteViewConfig {
                    provider: RemoteViewProvider::Rustdesk,
                    server_endpoint: "relay.example.com:21116".to_string(),
                    host_id: super::super::session_remote_view::host_id_for_session("d-teardown"),
                    access_token: None,
                    web_client_url: None,
                },
            )
            .expect("start the session's remote-view surface")
        };
        let view_pid = *surface.pids.first().expect("remote-view host PID");
        assert!(view_pid > 1, "sentinel remote-view PID {view_pid}");

        kill_one(&registry, "d-teardown").expect("kill the desktop session");

        // Make sure the fake session host never outlives the test, whatever the
        // assertions below do.
        unsafe {
            libc::kill(session_host_pid as libc::pid_t, libc::SIGKILL);
        }

        // The process first: an entry that is merely unlinked while the host
        // keeps serving is the worse half of the same defect.
        let host_gone = child_exited(view_pid);
        if !host_gone {
            // Never leak a host out of a failing test.
            unsafe {
                libc::kill(view_pid as libc::pid_t, libc::SIGKILL);
            }
        }
        assert!(
            host_gone,
            "the remote-view host {view_pid} survived `ah desktop session kill`: \
             the surface is not bounded by its session"
        );
        assert!(
            super::super::remote_view_registry::load("d-teardown").unwrap().is_none(),
            "killing the session left an orphaned remote-view registry entry"
        );
    }

    /// The other in-process end of a session: `DesktopSessionLifecycle::drop`
    /// unregisters through [`unregister_session`], and the surface must go with
    /// it. Asserted against a real detached host for the same reason as above.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(desktop_remote_view_registry, desktop_session_env)]
    fn unregistering_a_session_tears_down_its_remote_view_surface() {
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, SessionsDirGuard, child_exited, write_fake_host,
        };
        use ah_domain_types::remote_view::{RemoteViewConfig, RemoteViewProvider};

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));

        let surface = super::super::session_remote_view::start_surface(
            "d-unregister",
            &RemoteViewConfig {
                provider: RemoteViewProvider::Rustdesk,
                server_endpoint: "relay.example.com:21116".to_string(),
                host_id: super::super::session_remote_view::host_id_for_session("d-unregister"),
                access_token: None,
                web_client_url: None,
            },
        )
        .expect("start the session's remote-view surface");
        let view_pid = *surface.pids.first().expect("remote-view host PID");

        unregister_session("d-unregister");

        let host_gone = child_exited(view_pid);
        if !host_gone {
            unsafe {
                libc::kill(view_pid as libc::pid_t, libc::SIGKILL);
            }
        }
        assert!(
            host_gone,
            "the remote-view host {view_pid} outlived `unregister_session`"
        );
        assert!(
            super::super::remote_view_registry::load("d-unregister").unwrap().is_none(),
            "unregistering the session left an orphaned remote-view registry entry"
        );
    }

    /// Every backend tag `rpc_endpoint_for_backend` can write must round-trip
    /// back through `endpoint_from_entity`. A tag that is not stripped silently
    /// downgrades the session to the CLI default port, which is exactly how a
    /// macOS session ends up talking to another session's Appium server — or,
    /// as observed, to no server at all.
    #[test]
    fn every_backend_tag_round_trips_through_the_registry_endpoint() {
        for backend in [
            DesktopSessionBackend::Real,
            DesktopSessionBackend::Local,
            DesktopSessionBackend::Mock,
        ] {
            let endpoint = "http://127.0.0.1:53217";
            let tagged = rpc_endpoint_for_backend(backend, endpoint);
            let entity = Entity {
                rpc_endpoint: Some(tagged.clone()),
                ..sample_entity()
            };
            assert_eq!(
                endpoint_from_entity(&entity, DEFAULT_APPIUM_ENDPOINT),
                endpoint,
                "`{tagged}` must resolve back to the endpoint it encodes"
            );
            assert_eq!(
                backend_from_entity_kind(&entity),
                backend,
                "`{tagged}` must resolve back to the backend it encodes"
            );
        }
    }

    #[test]
    fn a_session_without_a_recorded_endpoint_falls_back() {
        let entity = Entity {
            rpc_endpoint: None,
            ..sample_entity()
        };
        assert_eq!(
            endpoint_from_entity(&entity, DEFAULT_APPIUM_ENDPOINT),
            DEFAULT_APPIUM_ENDPOINT
        );
    }

    fn sample_entity() -> Entity {
        Entity {
            id: "d-test".to_string(),
            name: None,
            kind: EntityKind::Desktop,
            profile: "local".to_string(),
            pid: 1,
            started_at: Utc::now(),
            pid_start_time: 1,
            owner_pid: 1,
            owner_pid_start_time: 1,
            rpc_endpoint: None,
            idle_timeout_seconds: 0,
            last_active_at: Utc::now(),
            schema_version: 1,
        }
    }

    fn isolated_metadata_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        // SAFETY: these tests are expected to run with isolated process-level
        // environment access under nextest; the variable only scopes this
        // module's file-backed metadata store.
        unsafe { std::env::set_var("AH_DESKTOP_SESSION_METADATA_DIR", dir.path()) };
        dir
    }

    #[tokio::test]
    async fn bind_creates_metadata_file_and_show_reads_it() {
        let _dir = isolated_metadata_dir();
        let sid = "sess-m10-bind-show";

        let res = SessionShowArgs {
            session: sid.to_string(),
            json: true,
        }
        .run()
        .await;
        assert!(res.is_ok());

        SessionBindArgs {
            session: sid.to_string(),
            platform: "imessage".to_string(),
            account: "+15551234567".to_string(),
            display_name: Some("Primary".to_string()),
            platform_account: Some("agent-harbor-3".to_string()),
            locale: Some("en-US".to_string()),
            timezone: Some("America/Los_Angeles".to_string()),
            hostname_suffix: Some("ah-mac-3".to_string()),
            json: true,
        }
        .run()
        .await
        .expect("bind");

        let stored = load_metadata(sid).expect("load").expect("metadata file exists");
        assert_eq!(stored.session_id, sid);
        assert_eq!(stored.platform_account.as_deref(), Some("agent-harbor-3"));
        assert_eq!(stored.platform_bindings.len(), 1);
        assert_eq!(stored.platform_bindings[0].platform, "imessage");
        assert_eq!(
            stored.platform_bindings[0].account_identifier,
            "+15551234567"
        );
        let fingerprint = stored.fingerprint.expect("fingerprint set");
        assert_eq!(fingerprint.locale, "en-US");
        assert_eq!(fingerprint.timezone, "America/Los_Angeles");
        assert_eq!(fingerprint.hostname_suffix.as_deref(), Some("ah-mac-3"));
    }

    #[tokio::test]
    async fn bind_appends_to_existing_session() {
        let _dir = isolated_metadata_dir();
        let sid = "sess-m10-multi-bind";

        SessionBindArgs {
            session: sid.to_string(),
            platform: "imessage".to_string(),
            account: "+15551111111".to_string(),
            display_name: None,
            platform_account: None,
            locale: None,
            timezone: None,
            hostname_suffix: None,
            json: true,
        }
        .run()
        .await
        .expect("bind 1");

        SessionBindArgs {
            session: sid.to_string(),
            platform: "signal".to_string(),
            account: "+15552222222".to_string(),
            display_name: None,
            platform_account: None,
            locale: None,
            timezone: None,
            hostname_suffix: None,
            json: true,
        }
        .run()
        .await
        .expect("bind 2");

        let stored = load_metadata(sid).expect("load").expect("metadata file exists");
        assert_eq!(stored.platform_bindings.len(), 2);
        assert_eq!(stored.platform_bindings[0].platform, "imessage");
        assert_eq!(stored.platform_bindings[1].platform, "signal");
    }

    #[tokio::test]
    async fn bind_requires_locale_and_timezone_for_fingerprint() {
        let _dir = isolated_metadata_dir();
        let sid = "sess-m10-fp-validation";

        let err = SessionBindArgs {
            session: sid.to_string(),
            platform: "imessage".to_string(),
            account: "+15551234567".to_string(),
            display_name: None,
            platform_account: None,
            locale: Some("en-US".to_string()),
            timezone: None,
            hostname_suffix: None,
            json: true,
        }
        .run()
        .await
        .expect_err("expected error when fingerprint partial");
        let msg = format!("{err:#}");
        assert!(msg.contains("--timezone"), "got: {msg}");
    }
}
