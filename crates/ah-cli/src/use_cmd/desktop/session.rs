// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared lifecycle and metadata integration for `ah desktop session`.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print user-facing output.

use std::path::{Path, PathBuf};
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

/// The `display_handle` a session carries when it has no display: what the
/// Linux substrate writes when there was no compositor and neither
/// `WAYLAND_DISPLAY` nor `DISPLAY` was set, and what [`load_metadata`]
/// substitutes for a handle whose display is provably gone.
///
/// One spelling for both, on purpose. Every consumer already knows how to
/// handle "this session has no display" — the sentinel is rejected centrally by
/// [`SessionDisplay::from_session_handle`] — and a session whose display has
/// died has exactly as much display as one that never had one.
pub(crate) const NO_DISPLAY: &str = "unknown-display";

/// The `display_handle` a Darwin session carries. It names the window server
/// rather than an X or Wayland display, so it classifies as no display at all
/// and is never probed.
pub(crate) const MACOS_DISPLAY: &str = "macos-aqua";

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
            SessionCommands::List(args) => args.run().await,
            SessionCommands::Info(args) => args.run().await,
            SessionCommands::Attach(args) => args.run(),
            SessionCommands::Shell(args) => args.run(),
            SessionCommands::Kill(args) => args.run().await,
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

    /// Width of the session's display in logical pixels (GuiAssert substrate
    /// only; requires --height)
    #[arg(long, requires = "height")]
    pub width: Option<u32>,

    /// Height of the session's display in logical pixels (GuiAssert substrate
    /// only; requires --width)
    #[arg(long, requires = "width")]
    pub height: Option<u32>,

    /// Physical pixels per logical pixel of the session's display (GuiAssert
    /// substrate only)
    #[arg(long)]
    pub scale: Option<f64>,

    /// Expose the session's display on a loopback VNC endpoint (GuiAssert
    /// substrate only; reported as `vnc` in the session record)
    #[arg(long)]
    pub vnc: bool,
}

impl NewSessionArgs {
    /// Whether any option only the GuiAssert substrate honours was given.
    pub(crate) fn has_guiassert_display_options(&self) -> bool {
        self.width.is_some() || self.height.is_some() || self.scale.is_some() || self.vnc
    }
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

    /// GuiAssert substrate: the GuiAssert session this host keeps Agent
    /// Harbor's policy for (the idle reaper, the registry entry, remote-view
    /// teardown). `session new` started it; this host stops it when the
    /// Agent Harbor session ends.
    #[arg(long)]
    pub guiassert_session: Option<String>,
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

pub(crate) fn metadata_path(session_id: &str) -> PathBuf {
    metadata_dir().join(format!("{session_id}.json"))
}

/// Read a session's metadata file **verbatim**, exactly as it is persisted.
///
/// This is the loader for callers that are about to *write* the session back
/// ([`apply_bind`], the Appium-restart path), and for callers that want the
/// recorded bytes rather than the session's present condition. Everything else
/// wants [`load_metadata`], which additionally answers whether the display the
/// handle names is still there.
///
/// The split exists because the liveness check in [`load_metadata`] rewrites
/// the returned value in memory. A read-modify-write caller that went through
/// it would *persist* that rewrite, erasing the recorded handle the moment a
/// display happened to be down — turning a transient, self-correcting
/// observation into a permanent one. Writers must see the file.
pub(crate) fn load_metadata_raw(session_id: &str) -> Result<Option<DesktopSession>> {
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

/// Load a session's metadata, with its recorded display checked against the
/// display that is actually there.
///
/// # What a consumer is promised
///
/// If the returned session's `display_handle` names a display, then as of the
/// instant of this call nothing could be observed that proves that display is
/// gone. A handle whose display *is* provably gone is replaced by the
/// [`NO_DISPLAY`] sentinel and the session's `state` drops from
/// [`DesktopSessionState::Ready`] to [`DesktopSessionState::Degraded`].
///
/// This is deliberately not a liveness *guarantee*, and cannot be one: the
/// display can die between this call and the consumer's use of it. What it
/// removes is the case that was permanent rather than racy — a handle that has
/// been dead for hours and that every consumer still believes.
///
/// # Why the suppression is in the handle rather than only in the state
///
/// Five call sites consume this field: [`SessionDisplay::from_session_handle`]
/// in `rustdesk_provider` (via `session_remote_view::session_display_handle`),
/// `convenience` twice, `actions::apply_wayland_input_environment`, and
/// `capture::DesktopCaptureEnv::from_metadata`; `linux_pointer` reads the raw
/// string as a path. Degrading only `state` would oblige all six to learn a
/// second field and agree on how to read it — which is precisely the shape of
/// the bug the shared classifier was introduced to end. Spelling the answer
/// into the field they already read gives every one of them the truth without
/// a line of change, and [`NO_DISPLAY`] is the spelling they already handle,
/// because it is what the Linux substrate writes for a session that never had
/// a display at all.
///
/// `state` changes too, because that is where an operator looks and because a
/// session whose display died *is* a degraded session — it is not stopped, and
/// it is no longer ready. Only [`DesktopSessionState::Ready`] is demoted: a
/// `Starting` session may legitimately not have its display up yet, and
/// `Stopped`/`Degraded` already say something at least as strong.
///
/// # Why this is not persisted
///
/// Nothing is written back. A display can return — an X server restarts, a
/// compositor is relaunched under the same socket path — and a `Degraded`
/// written to disk would outlive the condition it describes, needing a second
/// mechanism to clear it. Re-probing on read is self-correcting and needs no
/// lock on a path that several processes read concurrently.
///
/// # Cost
///
/// One `stat`-equivalent `connect(2)` on a unix socket, and only for a handle
/// that names a display at all. Every consumer of this field is on the verge of
/// spawning a process (`grim`, `wtype`, `wlrctl`, `ffmpeg`, a RustDesk host) or
/// opening a display connection, each of which costs orders of magnitude more,
/// so this is not cached: a cache would reintroduce exactly the staleness being
/// removed here in exchange for nothing measurable.
pub fn load_metadata(session_id: &str) -> Result<Option<DesktopSession>> {
    let probe = DisplayProbe::from_env();
    Ok(load_metadata_raw(session_id)?.map(|session| with_display_liveness(session, &probe)))
}

/// Apply [`load_metadata`]'s liveness rule to an already-loaded session.
///
/// Split out from [`load_metadata`] so the rule can be exercised against an
/// injected [`DisplayProbe`] — the real one reads ambient roots (`/tmp/.X11-unix`,
/// `XDG_RUNTIME_DIR`) that a test must not depend on and must not create.
pub(crate) fn with_display_liveness(
    mut session: DesktopSession,
    probe: &DisplayProbe,
) -> DesktopSession {
    let Some(display) = SessionDisplay::from_session_handle(&session.display_handle) else {
        return session;
    };
    if probe.liveness(&display) != DisplayLiveness::Dead {
        return session;
    }
    session.display_handle = NO_DISPLAY.to_string();
    if session.state == DesktopSessionState::Ready {
        session.state = DesktopSessionState::Degraded;
    }
    session
}

/// Persist a session's metadata. Creates the metadata dir on demand.
pub fn save_metadata(session: &DesktopSession) -> Result<()> {
    save_metadata_in(&metadata_dir(), session)
}

/// [`save_metadata`] into `dir`.
///
/// The metadata of a login-session desktop carries the Appium server's secret
/// endpoint (SEC-498), and `dir` defaults to one under the temporary directory,
/// which need not be per-user. So `dir` must be this user's alone: it is
/// created `0700`, an existing one this user owns is closed to others, and one
/// another user owns or could write into is refused
/// ([`ah_domain_types::private_dir::ensure_private_dir_tightened`]). The file
/// is written `0600` and replaces whatever was at its path, a planted link
/// included, without following it.
pub(crate) fn save_metadata_in(dir: &Path, session: &DesktopSession) -> Result<()> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "create the parent of the desktop session metadata dir {}",
                dir.display()
            )
        })?;
    }
    ah_domain_types::private_dir::ensure_private_dir_tightened(dir)
        .with_context(|| format!("desktop session metadata dir {}", dir.display()))?;
    let path = dir.join(format!("{}.json", session.session_id));
    let bytes =
        serde_json::to_vec_pretty(session).context("serialize desktop session metadata to JSON")?;
    ah_domain_types::private_dir::replace_private_file(&path, &bytes)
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
        if handle.is_empty() || handle == NO_DISPLAY || handle == MACOS_DISPLAY {
            return None;
        }
        if handle.contains(':') {
            Some(Self::X11(handle.to_string()))
        } else {
            Some(Self::Wayland(handle.to_string()))
        }
    }

    /// The filesystem socket this display would be reached through, when there
    /// is one this process can name.
    ///
    /// `None` means "not answerable from the filesystem", which is a different
    /// statement from "absent" — see [`DisplayProbe::liveness`].
    fn local_socket(&self, probe: &DisplayProbe) -> Option<PathBuf> {
        match self {
            Self::Wayland(socket) => {
                // Only the absolute spelling is answered, and the restriction
                // is not a shortcut.
                //
                // A bare `WAYLAND_DISPLAY` name is resolved against
                // `XDG_RUNTIME_DIR` — but against *whose*? This field is
                // persisted precisely so it can be read from another process
                // (`session_remote_view.rs:595`-`:618`), and that process is
                // typically an operator's shell, or an executor serving a
                // session that belongs to a pooled OS account. Its runtime
                // directory need not be the session's, so resolving a bare name
                // against it and then pronouncing the display dead would be a
                // verdict about the wrong directory — the same class of error
                // as the `/tmp/.X11-unix` scan below, reached from the other
                // side.
                //
                // Nothing is lost by declining it: `LinuxSubstrate` publishes
                // the *absolute* path (`linux_substrate.rs:316`-`:319`) exactly
                // so a client started by a different process need not inherit
                // its runtime directory, so every session this tree manages is
                // answered here. A bare name only ever arrives from the ambient
                // `WAYLAND_DISPLAY` fallback in `desktop_display_handle`, which
                // is the same "someone else's desktop" case.
                let path = Path::new(socket);
                path.is_absolute().then(|| path.to_path_buf())
            }
            Self::X11(display) => Some(probe.x11_socket_dir.join(local_x11_socket_name(display)?)),
        }
    }
}

/// The socket file name a **local** X display publishes under
/// [`DisplayProbe::x11_socket_dir`], or `None` when the display is not one this
/// host can see on its filesystem.
///
/// `DISPLAY` is `[host]:display[.screen]`. Only the two spellings that mean
/// "the unix socket on this machine" — an empty host (`:98`, `:0.0`) and the
/// explicit `unix` host (`unix:0`) — have a file to look at. Every other
/// spelling is a TCP display: `localhost:10.0` (what ssh X-forwarding hands
/// out), `host:0.0`, `192.168.1.9:0`. Those have **no local artefact at all**,
/// which is why they are `None` here rather than "missing".
///
/// This distinction is the whole reason the check is written this way. A
/// straight `/tmp/.X11-unix/` scan — the obvious cheap spelling — would see no
/// `X10` for `localhost:10.0` and pronounce that session dead, refusing exactly
/// the forwarded display that commit `31ad96505` fixed the classifier to
/// support. The forwarded case is not a hole in this check; it is the case the
/// check must decline to answer.
fn local_x11_socket_name(display: &str) -> Option<String> {
    let (host, rest) = display.rsplit_once(':')?;
    if !(host.is_empty() || host == "unix") {
        return None;
    }
    let number = rest.split('.').next()?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(format!("X{number}"))
}

/// What a [`DisplayProbe`] was able to establish about a display.
///
/// Three arms rather than a `bool`, because "I cannot tell" is a real and
/// common answer here and collapsing it either way is a bug: collapsing it to
/// dead refuses working forwarded X sessions, collapsing it to alive silently
/// re-tells the lie this type exists to stop. Callers must decide which of the
/// two they are doing, in the open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DisplayLiveness {
    /// A connection to the display's socket succeeded.
    Live,
    /// The display's socket is not there, or nothing is listening on it. This
    /// is the only arm that licenses suppressing a handle.
    Dead,
    /// Not answerable here: a TCP X display, a Wayland socket name with no
    /// `XDG_RUNTIME_DIR` to resolve it against, or a socket that exists and
    /// refused to answer for a reason other than having no listener.
    Unknown,
}

/// The ambient roots a display handle is resolved against.
///
/// Captured in a value rather than read inline so the rule can be tested
/// against directories a test owns. The production constructor is
/// [`Self::from_env`].
pub(crate) struct DisplayProbe {
    /// Where local X servers publish their sockets. `/tmp/.X11-unix` is the
    /// X.Org convention (`os/connection.c`, and `Xvfb`/`Xwayland` alike).
    ///
    /// There is no Wayland counterpart because a Wayland handle is only
    /// answered in its absolute spelling — see [`SessionDisplay::local_socket`].
    x11_socket_dir: PathBuf,
}

/// Overrides [`DisplayProbe::x11_socket_dir`], so a test can own the directory
/// a display's liveness is decided from. The same idiom as
/// `AH_DESKTOP_SESSION_METADATA_DIR`, and for the same reason: the real root is
/// shared with the developer's own desktop and must be neither read nor written
/// by a test.
const X11_SOCKET_DIR_ENV: &str = "AH_DESKTOP_X11_SOCKET_DIR";

/// The X.Org convention for where local X sockets live.
const DEFAULT_X11_SOCKET_DIR: &str = "/tmp/.X11-unix";

impl DisplayProbe {
    /// The probe that describes this host.
    pub(crate) fn from_env() -> Self {
        Self {
            x11_socket_dir: std::env::var_os(X11_SOCKET_DIR_ENV)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_X11_SOCKET_DIR)),
        }
    }

    /// A probe with its root stated explicitly, for tests.
    #[cfg(test)]
    pub(crate) fn with_x11_socket_dir(x11_socket_dir: PathBuf) -> Self {
        Self { x11_socket_dir }
    }

    /// What can be established about `display`, cheaply and without a protocol
    /// library.
    ///
    /// # What is answered, and what is not
    ///
    /// - **Wayland, named absolutely** — answered. The socket is a real file,
    ///   and the absolute form is what `LinuxSubstrate` writes
    ///   (`linux_substrate.rs:316`-`:319`), so every session this tree manages
    ///   falls here. A compositor that exited unlinks it; one that was killed
    ///   leaves it behind with nothing listening, and the `connect` below
    ///   separates those two from a live one.
    /// - **Wayland, named barely** (`wayland-0`) — **not answered**: the name
    ///   is relative to a runtime directory this process may not share with the
    ///   session. See [`SessionDisplay::local_socket`].
    /// - **Local X11** (`:N`, `unix:N`) — answered, the same way, against
    ///   `/tmp/.X11-unix/XN`.
    /// - **Remote or forwarded X11** (`localhost:10.0`, `host:0`) — **not
    ///   answered**, and deliberately left best-effort. There is no local
    ///   artefact, so the only honest probe is a TCP connect to `6000+N` (or a
    ///   full X handshake). That is rejected here: it puts a network operation
    ///   on `capture`, `actions` and `linux_pointer`, each of which then
    ///   inherits a new stall mode — a dropped SYN costs the whole connect
    ///   timeout on every screenshot — and it buys a verdict about a display
    ///   this process does not own. Such a handle therefore keeps being
    ///   believed, which is the pre-existing behaviour and not a regression;
    ///   what it is not is *wrongly disbelieved*, which a `/tmp/.X11-unix` scan
    ///   would have made it.
    ///
    /// # Why `connect` rather than `exists`
    ///
    /// Existence alone misses the case the task names first — a server that
    /// *died* rather than exited. X.Org and sway both unlink on a clean exit
    /// but not on a crash, so a stale socket file is exactly the artefact of
    /// the failure this is meant to catch. `connect(2)` on such a file answers
    /// `ECONNREFUSED` because nothing holds the listening end, and it needs no
    /// protocol library, no dependency and no spawn.
    ///
    /// Only `ENOENT` and `ECONNREFUSED` are read as dead. Anything else —
    /// `EACCES` on a socket owned by another account, `EAGAIN` from a listener
    /// whose accept queue is momentarily full — describes the *prober*, not the
    /// display, and answers [`DisplayLiveness::Unknown`]. The whole table, with
    /// the kernel sources each row was read off, is on [`connect_verdict`]; the
    /// reason the connect is non-blocking, which is what makes `EAGAIN`
    /// reachable at all, is on [`connect_liveness`].
    pub(crate) fn liveness(&self, display: &SessionDisplay) -> DisplayLiveness {
        let Some(socket) = display.local_socket(self) else {
            return DisplayLiveness::Unknown;
        };
        connect_liveness(&socket)
    }
}

/// What a `connect(2)` result establishes about the display behind a socket.
///
/// Stated exhaustively, and split out as a pure function of the errno so every
/// row can be asserted directly — see
/// [`only_an_absent_or_unlistened_socket_reads_as_a_dead_display`](tests::only_an_absent_or_unlistened_socket_reads_as_a_dead_display).
/// The row that matters most, `EAGAIN`, is produced by a kernel state only one
/// of this tree's two Unix platforms can reach at all, and a rule that can be
/// tested only where it can be staged is a rule that is not tested. That is not
/// hypothetical: the first version of this probe *documented* the `EAGAIN` row
/// while using [`std::os::unix::net::UnixStream::connect`], a blocking connect,
/// for which `AF_UNIX` can never return it.
///
/// # Dead — the display is provably not there. Only these two.
///
/// - `ENOENT` — nothing at the path. A display server that exits cleanly
///   unlinks its socket, so this is the ordinary "it is gone".
/// - `ECONNREFUSED` — a socket node with nothing holding its listening end:
///   exactly the artefact a *crashed* X.Org or sway leaves behind, and the case
///   an `exists()` check calls alive. Unambiguous on Linux. **Not** unambiguous
///   on macOS — see the residual on [`connect_liveness`].
///
/// # Unknown — the errno describes the prober, its luck or its configuration.
///
/// - `EAGAIN` (numerically `EWOULDBLOCK` on both platforms, hence one arm) —
///   the listener is there and its accept queue is full. Reading a momentarily
///   saturated backlog as `Dead` would blind a session whose compositor is
///   merely busy, which is the precise false-dead this whole check exists to
///   avoid causing.
/// - `EACCES`, `EPERM` — the socket belongs to another account, or an LSM or
///   sandbox profile refused the connect. A display this process cannot reach
///   is not a display that is not there.
/// - `ENOTSOCK` — the path exists and is not a socket. macOS reports this
///   (`unp_connect`, `vp->v_type != VSOCK`); Linux folds the same fixture into
///   `ECONNREFUSED` (`unix_find_other`, `!S_ISSOCK(inode->i_mode)`), so this
///   one fixture is genuinely read differently on the two platforms. Neither
///   verdict is `Live`, which is the property that matters.
/// - `ENOTDIR`, `ELOOP`, `ENAMETOOLONG` — the path could not be walked. A
///   statement about the path, not about a server.
/// - `EINTR` — a signal arrived. Says nothing; the next consumer re-probes.
/// - anything else — by construction. The two `Dead` rows are the only ones
///   that license suppressing a session's display, so an errno nobody
///   anticipated must not silently join them.
///
/// # Live
///
/// - success — a listener took the connection onto its accept queue.
/// - `EINPROGRESS` — unreachable on both platforms this builds for: `AF_UNIX`
///   stream connect completes synchronously in `unix_stream_connect` (Linux)
///   and `unp_connect` (macOS), so neither ever defers one. Mapped rather than
///   left to the catch-all because a deferred connect has already been queued
///   *against a listening socket*, which is the exact fact this probe is after;
///   it is emphatically not a failure, and must never reach the `Dead` rows.
#[cfg(unix)]
fn connect_verdict(errno: i32) -> DisplayLiveness {
    match errno {
        libc::ENOENT | libc::ECONNREFUSED => DisplayLiveness::Dead,
        libc::EINPROGRESS => DisplayLiveness::Live,
        libc::EAGAIN => DisplayLiveness::Unknown,
        libc::EACCES | libc::EPERM => DisplayLiveness::Unknown,
        libc::ENOTSOCK => DisplayLiveness::Unknown,
        libc::ENOTDIR | libc::ELOOP | libc::ENAMETOOLONG => DisplayLiveness::Unknown,
        libc::EINTR => DisplayLiveness::Unknown,
        _ => DisplayLiveness::Unknown,
    }
}

/// `connect(2)` to `socket` on a **non-blocking** descriptor, and read the
/// verdict off the result with [`connect_verdict`].
///
/// # Why not [`std::os::unix::net::UnixStream::connect`]
///
/// Because it is a *blocking* connect with no timeout, and on Linux the stall
/// it can take is unbounded. `unix_stream_connect` (`net/unix/af_unix.c`)
/// answers `EAGAIN` for a full accept queue **only when `timeo == 0`**; a
/// blocking socket instead enters `unix_wait_for_peer()` and sleeps until the
/// listener drains. A compositor that is alive but wedged — one that has
/// stopped calling `accept()` — would therefore hang this probe indefinitely,
/// and with it `capture`, `actions`, `linux_pointer` and `ah desktop session
/// show`, which was a pure file read before this check existed. Turning a
/// display-liveness check into a new way to hang every consumer of the field is
/// a strictly worse bug than the one being fixed.
///
/// `O_NONBLOCK` removes that stall *and* is the only way the `EAGAIN` row of
/// [`connect_verdict`] is reachable at all — which is what makes the
/// documentation there a claim about this code rather than about an errno it
/// can never see.
///
/// # Why raw `libc`
///
/// [`std::os::unix::net::UnixStream`] has no non-blocking, timed or
/// unconnected constructor, so there is nothing in `std` to put in
/// `O_NONBLOCK` before connecting. `libc` is already a `cfg(unix)` dependency
/// of this crate and the desktop module already calls into it
/// (`linux_substrate.rs:470`, `login_session_cmd.rs:645`), so this costs no new
/// dependency and no lockfile churn. `socket2` would wrap the same three calls
/// safely, but it is not a direct dependency of `ah-cli` today, and taking one
/// on for a dozen lines of `socket`/`fcntl`/`connect` is the worse trade.
///
/// # Why not a thread with a timeout
///
/// The obvious alternative — spawn a thread, do the blocking connect there,
/// join with a deadline — was rejected on three counts. It puts a thread spawn
/// on a path that runs on every `capture`, `actions` and `session show`. It
/// cannot *cancel* the blocking connect, so a wedged compositor leaks one
/// parked thread per probe for the life of the process. And it answers
/// `Unknown` by wall-clock *timeout*, converting a fact the kernel will state
/// immediately into a guess whose accuracy depends on load. The non-blocking
/// connect reaches the same answer with no spawn, no leak and no wait.
///
/// # Why there is no bounded wait either
///
/// None is needed. `AF_UNIX` stream connect is synchronous on both platforms —
/// it completes or it fails, it never leaves a connect genuinely in progress —
/// so a wait could only *re-probe*, and a re-probe answers about a different
/// instant than the one the caller is told about. The single case a retry could
/// in principle improve is the macOS conflation below, and it cannot fix that
/// either: a permanently wedged listener refuses every attempt alike. It would
/// buy nondeterminism and latency on the path whose verdict is already
/// "refuse".
///
/// # Residual: macOS cannot separate a stale node from a saturated backlog
///
/// On Linux the two are distinct errnos, so the rule above is exact. On
/// macOS/BSD they are not: `unp_connect` reaches `ECONNREFUSED` both when the
/// path's vnode has no socket attached (`so2 == NULL` — the stale node) and
/// when `so2->so_qlen >= so2->so_qlimit` (the full queue). `connect(2)` is the
/// only interface that answers "is something listening here?" without
/// privileged process introspection, so on that platform the two are genuinely
/// indistinguishable and a wedged compositor reads `Dead`. This is recorded
/// rather than papered over. It is not reachable in production: a macOS session
/// carries [`MACOS_DISPLAY`], which [`SessionDisplay::from_session_handle`]
/// rejects, so no Darwin session is ever probed — the conflation is observable
/// only from the unit tests that run there, which assert it explicitly.
///
/// # Residual: path resolution is still the kernel's
///
/// `O_NONBLOCK` bounds the *connect*. It does not bound `namei`/`kern_path`, so
/// a socket path that crosses a hung network or FUSE mount can still stall in
/// path lookup — as would `exists()`, `stat` or anything else that names the
/// file. Nothing at this layer can fix that.
#[cfg(unix)]
fn connect_liveness(socket: &Path) -> DisplayLiveness {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let path = socket.as_os_str().as_bytes();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    // `>=` leaves room for the terminating NUL. A path too long for `sun_path`
    // is a path no display server could have bound either — but that is a fact
    // about the path, not about a server, so it answers `Unknown` for the same
    // reason `ENAMETOOLONG` does.
    if path.len() >= addr.sun_path.len() {
        return DisplayLiveness::Unknown;
    }
    for (slot, byte) in addr.sun_path.iter_mut().zip(path) {
        // `c_char` is `i8` on x86_64 and `u8` on aarch64 Linux; the cast is
        // what makes this one line work on both.
        *slot = *byte as libc::c_char;
    }
    // `offsetof(sockaddr_un, sun_path)` without the macro: `sun_path` is the
    // trailing member on both platforms, and its elements are one byte each.
    let sun_path_offset = std::mem::size_of::<libc::sockaddr_un>() - addr.sun_path.len();
    let addr_len = (sun_path_offset + path.len() + 1) as libc::socklen_t;

    // Out of descriptors, or `AF_UNIX` unavailable: about the prober.
    let Some(fd) = nonblocking_unix_socket() else {
        return DisplayLiveness::Unknown;
    };

    let connected = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            std::ptr::from_ref(&addr).cast::<libc::sockaddr>(),
            addr_len,
        )
    };
    if connected == 0 {
        return DisplayLiveness::Live;
    }
    connect_verdict(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

/// A fresh `AF_UNIX` stream descriptor in `O_NONBLOCK`, or `None` when it could
/// not be created or could not be put into that mode.
///
/// This one line is what the whole reshaping of [`connect_liveness`] rests on,
/// and it is split out so it can be asserted *directly* — see
/// [`the_probes_socket_cannot_block`](tests::the_probes_socket_cannot_block).
/// The behaviour it buys cannot be staged everywhere: the stall it removes is
/// Linux's `unix_wait_for_peer()`, and a Darwin host has no way to observe any
/// difference between a blocking and a non-blocking `AF_UNIX` connect, so
/// without an assertion on the flag itself the load-bearing line of this fix
/// would have no test on the host it was written on.
#[cfg(unix)]
fn nonblocking_unix_socket() -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a fresh descriptor nothing else owns. `OwnedFd` closes
    // it on every path out of the caller, including the early `Unknown`
    // returns and the `EINPROGRESS` case, where the close also aborts the
    // half-open connection instead of leaving it on the peer's queue.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    // `SOCK_NONBLOCK` would fold this into the `socket` call, but it is a Linux
    // extension; `fcntl` is the spelling both platforms have.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return None;
    }
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return None;
    }
    Some(fd)
}

/// Windows has neither of the two display servers this classifies, and no
/// `AF_UNIX` client in `std`; nothing here can be established.
#[cfg(not(unix))]
fn connect_liveness(_socket: &Path) -> DisplayLiveness {
    DisplayLiveness::Unknown
}

fn apply_bind(args: &SessionBindArgs) -> Result<DesktopSession> {
    // Raw: this path ends in `save_metadata`, and must not persist a display
    // that merely happened to be down when the bind ran — see
    // [`load_metadata_raw`].
    let mut session = match load_metadata_raw(&args.session)? {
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
        // GuiAssert substrate (GA5a): GuiAssert starts the desktop, Agent
        // Harbor keeps the session id, the registry entry and the lifecycle
        // host's policy (super::substrate_session).
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate_session::run_new(&ga, &self).await;
        }
        if self.has_guiassert_display_options() {
            bail!(
                "--width, --height, --scale and --vnc are honoured by the GuiAssert desktop \
                 substrate only (`--substrate guiassert`); the native Linux session sizes its \
                 own display"
            );
        }
        let created = create_desktop_session(CreateDesktopSessionOptions {
            name: self.name,
            idle_timeout: Duration::from_secs(resolve_requested_idle_timeout(self.idle_timeout)?),
            endpoint: DEFAULT_APPIUM_ENDPOINT.to_string(),
            guiassert_session: None,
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
    async fn run(self) -> Result<()> {
        // A session that died without running any of its teardown paths (a
        // SIGKILLed host, a crashed machine) leaves its detached remote-view
        // host running. Sweep those before listing: this is the reachable
        // backstop described on `reap_orphaned_surfaces`.
        let _ = super::session_remote_view::reap_orphaned_surfaces();
        // Likewise a GuiAssert desktop whose lifecycle host died that way.
        let _ = super::substrate_session::reap_orphaned_desktops();
        let registry = Registry::open(EntityKind::Desktop)?;
        let mut entities = registry.list()?;
        entities.sort_by(|a, b| a.id.cmp(&b.id));

        // GuiAssert substrate: each session joined with GuiAssert's own
        // `session-list` record (its state, displays, environment).
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate_session::run_list(&ga, &entities, self.json).await;
        }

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
    async fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let entity = match registry.get(&self.id_or_name)? {
            Some(entity) => entity,
            None => exit_session_not_found(&self.id_or_name),
        };

        // GuiAssert substrate: the state is GuiAssert's `session-info`
        // reading, never the lifecycle host's say-so.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate_session::run_info(&ga, &entity, self.json).await;
        }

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
    async fn run(self) -> Result<()> {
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
        let _ = super::substrate_session::reap_orphaned_desktops();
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
            // The replacement is bounded by the session's lifecycle host, like
            // the server it replaces (SEC-498).
            let record = super::macos_appium::restart_server(
                &session_id,
                &endpoint,
                &log_path,
                target.entity.pid,
            )
            .await?;
            let endpoint = record.endpoint.clone();
            let shown = super::appium_server::redacted_endpoint(&endpoint);

            // The session identity is what recovery must preserve; assert it
            // here rather than trusting the call above, so a regression that
            // rebound the session to a new id cannot pass silently.
            // Raw: this is a read-modify-write of the persisted file, so it
            // must see the file — see [`load_metadata_raw`].
            if let Some(mut metadata) = load_metadata_raw(&session_id)? {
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
                        "endpoint": shown,
                        "previousPid": previous.as_ref().map(|r| r.pid),
                        "pid": record.pid,
                        "restartCount": record.restart_count,
                        "log": log_path.display().to_string(),
                    }))?
                );
            } else {
                println!(
                    "Restarted Appium for desktop session {session_id} at {shown} \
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
///
/// It is in a directory of its own that only the operator can enter, beside
/// the server's config file: both carry the server's secret base path (SEC-498).
pub(crate) fn macos_appium_log_path(session_id: &str) -> PathBuf {
    desktop_session_artifacts_dir(session_id).join("appium").join("appium.log")
}

impl SessionShowArgs {
    pub async fn run(self) -> Result<()> {
        match load_metadata(&self.session)? {
            Some(session) => {
                if self.json {
                    let mut value = serde_json::to_value(&session)?;
                    redact_appium_secret(&mut value, &session.appium_endpoint);
                    let output = serde_json::to_string_pretty(&value)?;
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
        // GuiAssert substrate: GuiAssert's session host runs the desktop;
        // this host keeps only Agent Harbor's policy for it.
        if let Some(guiassert_session) = self.guiassert_session.clone() {
            return super::substrate_session::run_host(&self, &guiassert_session).await;
        }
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
        // The endpoint this session is registered with. On macOS it gains the
        // Appium server's secret base path once the server is up (SEC-498).
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut session_endpoint = self.endpoint.clone();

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
            // The Appium config and log carry the secret base path: the
            // artifacts dir and its parent must be this user's alone (SEC-498).
            let artifacts_dir = private_session_artifacts_dir(&std::env::temp_dir(), &self.id)?;
            // Bounded by this host: if it dies without its teardown, the
            // server stops too (SEC-498).
            let record = super::macos_appium::start_server(
                &self.id,
                &self.endpoint,
                0,
                &macos_appium_log_path(&self.id),
                std::process::id(),
            )
            .await?;
            session_endpoint = record.endpoint;

            let metadata = DesktopSession {
                session_id: self.id.clone(),
                host_id: gethostname::gethostname().to_string_lossy().to_string(),
                // macOS admits no second GUI login session for the same user,
                // so a macOS desktop session is always the current user's.
                execution_mode: ExecutionMode::CurrentUser,
                owner_account: std::env::var("USER").unwrap_or_else(|_| "agent".to_string()),
                display_handle: MACOS_DISPLAY.to_string(),
                accessibility_handle: "macos-axuielement".to_string(),
                appium_endpoint: session_endpoint.clone(),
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
                super::macos_appium::stop_server_async(&self.id).await;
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
            rpc_endpoint: Some(rpc_endpoint_for_backend(backend, &session_endpoint)),
            idle_timeout: Duration::from_secs(self.idle_timeout),
        }) {
            Ok(entity) => entity,
            Err(error) => {
                #[cfg(target_os = "linux")]
                if let Some(child) = webdriver.as_mut() {
                    terminate_managed_child(child, "AT-SPI WebDriver");
                }
                #[cfg(target_os = "macos")]
                super::macos_appium::stop_server_async(&self.id).await;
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
        super::macos_appium::stop_server_async(&self.id).await;
        let _ = std::fs::remove_file(metadata_path(&self.id));
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CreateDesktopSessionOptions {
    pub name: Option<String>,
    pub idle_timeout: Duration,
    pub endpoint: String,
    /// GuiAssert substrate: the GuiAssert session (already started) whose
    /// policy the lifecycle host keeps. `None` for a native session.
    pub guiassert_session: Option<String>,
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
    // A macOS server drives the operator's login session: it takes a port from
    // the range the sandbox denies to agents (SEC-498).
    #[cfg(target_os = "macos")]
    if backend.is_local() {
        return super::appium_server::allocate_reserved_endpoint();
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

pub(crate) fn desktop_session_artifacts_dir(session_id: &str) -> PathBuf {
    artifacts_dir_under(&std::env::temp_dir(), session_id)
}

fn artifacts_dir_under(base: &Path, session_id: &str) -> PathBuf {
    base.join("ah-desktop-artifacts").join(session_id)
}

/// The session's artifacts dir under `base` (the temporary directory), with
/// both it and the shared `ah-desktop-artifacts` above it created `0700` and
/// owned by this user. An existing one this user owns is closed to others; one
/// another user owns or could write into is refused, so a `base` shared by
/// several users (a `TMPDIR` of `/tmp`) cannot be used to plant or swap the
/// Appium config (SEC-498).
// Only the macOS login-session path calls it; its tests run on every Unix.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn private_session_artifacts_dir(base: &Path, session_id: &str) -> Result<PathBuf> {
    let dir = artifacts_dir_under(base, session_id);
    for level in [dir.parent().unwrap_or(base), dir.as_path()] {
        ah_domain_types::private_dir::ensure_private_dir_tightened(level)
            .with_context(|| format!("desktop artifacts dir {}", level.display()))?;
    }
    Ok(dir)
}

#[cfg(target_os = "linux")]
pub(crate) fn sway_ipc_socket_for_entity(entity: &Entity) -> Option<PathBuf> {
    let mut runtime_dirs = Vec::new();
    if let Ok(Some(metadata)) = load_metadata(&entity.id) {
        // Through the shared classifier rather than `PathBuf::from` on the raw
        // string. This was the sixth consumer of `display_handle` and the last
        // one still reading it as a path; behaviour is unchanged, because the
        // `is_absolute` guard below already rejected both sentinels and every X
        // display spelling. What changes is that the guard is no longer *load
        // bearing by accident*: "unchanged behaviour reached by re-deriving the
        // rule locally" is exactly how the five-site divergence that commit
        // `31ad96505` fixed came about, and the handle now has one more shape
        // (a display suppressed by `load_metadata`) that only the classifier is
        // authoritative about.
        if let Some(SessionDisplay::Wayland(socket)) =
            SessionDisplay::from_session_handle(&metadata.display_handle)
        {
            let display = PathBuf::from(socket);
            if display.is_absolute() {
                if let Some(parent) = display.parent() {
                    runtime_dirs.push(parent.to_path_buf());
                }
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
        .unwrap_or_else(|| NO_DISPLAY.to_string())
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
    let id = new_session_id();
    let options = CreateDesktopSessionOptions {
        endpoint: resolve_session_endpoint(&options.endpoint)?,
        ..options
    };
    register_through_lifecycle_host(&id, &options).await
}

/// A fresh Agent Harbor desktop `sessionId`: `d-` and 12 hex digits (48
/// bits) from the OS random source. Under the GuiAssert substrate it is also
/// the GuiAssert session's `--name`, so the two ids coincide.
///
/// The digits used to be the first 12 of a v7 UUID, which are its creation
/// millisecond and nothing else (SEC-522): an id could be guessed from the time
/// a session was created, and two sessions created in the same millisecond
/// got the same one. The length is unchanged, so every place that names a
/// file or socket after the id keeps its length.
pub(crate) fn new_session_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 6];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("d-{hex}")
}

/// Spawn the lifecycle host for session `id` and wait until it has
/// registered the session (or exited, or timed out). From then on the host's
/// policy loop owns the session's end.
pub(crate) async fn register_through_lifecycle_host(
    id: &str,
    options: &CreateDesktopSessionOptions,
) -> Result<Entity> {
    let registry = Registry::open(EntityKind::Desktop)?;
    let owner = owner_process_ref()?;
    let (mut host, lifecycle_log_path) = spawn_lifecycle_host(id, options, owner)?;
    let deadline = std::time::Instant::now() + desktop_session_registration_timeout()?;
    loop {
        if let Some(entity) = registry.get(id)? {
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
    let id = new_session_id();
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

/// Register Agent Harbor session `id`, whose desktop is GuiAssert session
/// `guiassert_id`, as owned by this process (an agent-owned session, `ah
/// agent start --with-desktop`): the entry lives exactly as long as this
/// process, is never idle-reaped, and resolves to the GuiAssert session like
/// one `session new` registered (`profile` [`GUIASSERT_PROFILE`],
/// `rpc_endpoint` `guiassert:<id>`).
pub(crate) fn register_current_process_guiassert_session(
    id: &str,
    name: Option<String>,
    guiassert_id: &str,
) -> Result<Entity> {
    let registry = Registry::open(EntityKind::Desktop)?;
    let self_ref = self_process_ref()?;
    let owner = owner_process_ref().unwrap_or(self_ref);
    registry
        .register(NewEntity {
            id: id.to_string(),
            name,
            profile: GUIASSERT_PROFILE.to_string(),
            pid: self_ref.pid,
            pid_start_time: self_ref.start_time,
            owner_pid: owner.pid,
            owner_pid_start_time: owner.start_time,
            rpc_endpoint: Some(format!("{GUIASSERT_ENDPOINT_PREFIX}{guiassert_id}")),
            idle_timeout: Duration::ZERO,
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
            guiassert_session: None,
        })
        .await?;
        eprintln!("Created desktop session: {}", entity.id);
        (entity, true)
    } else {
        match resolve_target_session(&registry, explicit)? {
            Some(entity) => (entity, false),
            None => {
                refuse_implicit_real_session(DesktopSessionBackend::from_env())?;
                let entity = create_desktop_session(CreateDesktopSessionOptions {
                    name: None,
                    idle_timeout: Duration::from_secs(default_idle_timeout_secs()?),
                    endpoint: endpoint.to_string(),
                    guiassert_session: None,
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

/// Refuse to create a desktop session implicitly — as a side effect of a
/// verb that found none — when it would drive the operator's own login session
/// (SEC-498).
///
/// Such a session starts an automation server that types into and reads the
/// operator's real desktop, Terminal included, for as long as the session
/// lives. Starting one is the operator's decision, so it takes an explicit
/// request: `ah desktop session new`, or `--new` on the verb. An isolated
/// (`real` on Linux) or `mock` session is still created on demand.
pub(crate) fn refuse_implicit_real_session(backend: DesktopSessionBackend) -> Result<()> {
    if backend.is_local() {
        bail!(
            "no desktop session is running, and one would drive your own login session \
             (backend `local`{}), so it is not started implicitly. Start it explicitly with \
             `ah desktop session new` (or pass `--new`), then run the command again",
            if cfg!(target_os = "macos") {
                ", the only backend on macOS"
            } else {
                ""
            }
        );
    }
    Ok(())
}

pub(crate) fn resolve_existing_target_session(
    explicit: Option<&str>,
    endpoint: &str,
) -> Result<DesktopTargetSession> {
    let registry = Registry::open(EntityKind::Desktop)?;
    let entity = match resolve_target_session(&registry, explicit)? {
        Some(entity) => entity,
        None => {
            return Err(
                DesktopSessionUnavailable("No desktop session resolved".to_string()).into(),
            );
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
            None => Err(DesktopSessionUnavailable(format!(
                "Desktop session not found: {id_or_name}"
            ))
            .into()),
        };
    }

    if let Ok(value) = std::env::var(EntityKind::Desktop.env_var()) {
        if !value.trim().is_empty() {
            return match registry.get(value.trim())? {
                Some(entity) => Ok(Some(entity)),
                None => Err(DesktopSessionUnavailable(format!(
                    "{} points to a missing desktop session: {}",
                    EntityKind::Desktop.env_var(),
                    value.trim()
                ))
                .into()),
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
    if let Some(guiassert_session) = options.guiassert_session.as_deref() {
        // The host runs on the GuiAssert substrate too (`--substrate` is per
        // process): its liveness check and its final `session-stop` go
        // through the binding.
        cmd.arg("--guiassert-session")
            .arg(guiassert_session)
            .arg("--substrate")
            .arg("guiassert");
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

pub(crate) fn resolve_requested_idle_timeout(value: u64) -> Result<u64> {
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

pub(crate) fn ensure_unique_name(name: Option<&str>) -> Result<()> {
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

pub(crate) fn entity_json(entity: &Entity) -> Value {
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
    redact_appium_secret(
        &mut value,
        &endpoint_from_entity(entity, DEFAULT_APPIUM_ENDPOINT),
    );
    value
}

/// Hide the secret base path of the Appium endpoint `endpoint` wherever it
/// appears in `value`'s strings (the `endpoint` and the registry's
/// `rpcEndpoint` both carry it): anyone who reads the output, or a log it
/// lands in, must not learn the path that unlocks the server (SEC-498).
pub(crate) fn redact_appium_secret(value: &mut Value, endpoint: &str) {
    #[cfg(unix)]
    {
        let Some(secret) = super::appium_server::parse_endpoint(endpoint)
            .ok()
            .and_then(|address| address.base_path)
            .filter(|path| path.len() > 1)
        else {
            return;
        };
        fn walk(value: &mut Value, secret: &str) {
            match value {
                Value::String(text) if text.contains(secret) => {
                    *text = text.replace(secret, "/<secret>");
                }
                Value::Array(items) => items.iter_mut().for_each(|item| walk(item, secret)),
                Value::Object(map) => map.values_mut().for_each(|item| walk(item, secret)),
                _ => {}
            }
        }
        walk(value, &secret);
    }
    #[cfg(not(unix))]
    let _ = (value, endpoint);
}

pub(crate) fn should_reap(entity: &Entity) -> bool {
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

pub(crate) fn self_process_ref() -> Result<ProcessRef> {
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

/// The registry tag of a GuiAssert-backed session's `rpc_endpoint`: the rest
/// of the value is the GuiAssert session id (the Agent Harbor session id for
/// an isolated session, `host` for a `local` one).
pub(crate) const GUIASSERT_ENDPOINT_PREFIX: &str = "guiassert:";

/// The registry `profile` of GuiAssert-backed sessions, so implicit
/// resolution under the GuiAssert substrate considers only them
/// ([`Registry::resolve_default`]'s profile filter).
pub(crate) const GUIASSERT_PROFILE: &str = "guiassert";

/// The GuiAssert session a registry entry's desktop is, when GuiAssert owns
/// it.
pub(crate) fn guiassert_session_of(entity: &Entity) -> Option<String> {
    entity
        .rpc_endpoint
        .as_deref()
        .and_then(|endpoint| endpoint.strip_prefix(GUIASSERT_ENDPOINT_PREFIX))
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

fn backend_from_entity(entity: &Entity) -> &'static str {
    if guiassert_session_of(entity).is_some() {
        return "guiassert";
    }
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
        // A GuiAssert session on the caller's own desktop.
        Some(endpoint)
            if endpoint.strip_prefix(GUIASSERT_ENDPOINT_PREFIX)
                == Some(ah_desktop_guiassert::HOST_SESSION) =>
        {
            DesktopSessionBackend::Local
        }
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

pub(crate) fn print_shell_banner(entity: &Entity) {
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

pub(crate) fn spawn_session_shell(entity: &Entity) -> Result<i32> {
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

/// The kill switch's local half (`ah desktop stop-all`, SEC-498): end every
/// desktop session that drives the operator's own login session, returning
/// their ids.
///
/// Such a session runs an automation server in the operator's real desktop;
/// revoking desktop input at the daemon leaves that server up, so the switch
/// ends the session itself — its lifecycle host's teardown stops the server,
/// and the server's host-death guard stops it if the host is killed outright
/// (`appium_server::spawn_guarded`). Isolated and mock sessions drive no
/// operator desktop and are left running. Every session is tried even if one
/// fails; the first failure is returned after all were tried.
pub(crate) fn stop_real_session_desktops() -> Result<Vec<String>> {
    // No runtime dir means no session could ever have registered here.
    if matches!(
        ah_automation_sessions::runtime_dir(),
        Err(ah_automation_sessions::Error::NoRuntimeDir)
    ) {
        return Ok(Vec::new());
    }
    let registry = Registry::open(EntityKind::Desktop)?;
    let mut stopped = Vec::new();
    let mut first_error = None;
    for entity in registry.list()? {
        if !backend_from_entity_kind(&entity).is_local() {
            continue;
        }
        match kill_one(&registry, &entity.id) {
            Ok(()) => stopped.push(entity.id),
            Err(error) => {
                first_error.get_or_insert(error.context(format!(
                    "stop desktop session {} (it drives your login session)",
                    entity.id
                )));
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(stopped),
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
    // A GuiAssert-backed session's desktop is stopped through GuiAssert
    // first, and synchronously, whichever substrate this command selected:
    // the registry entry records that GuiAssert owns the desktop, so this is
    // not a fallback. Stopping it before the lifecycle host is signalled
    // means a slow compositor shutdown is never cut short by the host's
    // SIGKILL deadline, and a desktop that cannot be stopped keeps its
    // registry entry so the kill can be retried.
    if let Some(guiassert_session) = guiassert_session_of(&entity) {
        super::substrate_session::stop_desktop(&entity.id, &guiassert_session)?;
    }
    let _ = registry.remove(&entity.id)?;
    // Before the host itself is signalled, and unconditionally: the surface's
    // lifetime is the session's. See `teardown_session_remote_view`.
    teardown_session_remote_view(&entity.id);
    terminate_process(entity.pid);
    // The host's own teardown stops its Appium server and that server's
    // WebDriverAgent (SEC-764), but `terminate_process` SIGKILLs a host that
    // takes longer than its deadline, and the server is in a process group of
    // its own. The server's record outlives such a host, so finish the stop
    // here; after a completed teardown the record is gone and this does
    // nothing. Synchronous and bounded (~15 s), like the rest of the kill.
    #[cfg(target_os = "macos")]
    super::macos_appium::stop_server(&entity.id);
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

/// A desktop session a command named (or the environment named) does not
/// exist (SEC-520).
///
/// Session resolution used to `std::process::exit` here. That is right for the
/// `ah` process a user typed, but the same resolution runs inside the daemon
/// (a macOS desktop verb is performed there), where it ended the daemon for
/// every client: `ah desktop tree --session nope` from any caller stopped it.
/// It is now an error; `main` reports it and exits with
/// [`Self::EXIT_STATUS`] (`EX_UNAVAILABLE`), as before, and the daemon answers
/// the one request with it.
#[derive(Debug)]
pub struct DesktopSessionUnavailable(pub String);

impl DesktopSessionUnavailable {
    /// The exit status of an `ah` command that ends with this error.
    pub const EXIT_STATUS: i32 = EXIT_UNAVAILABLE;
}

impl std::fmt::Display for DesktopSessionUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DesktopSessionUnavailable {}

pub(crate) fn exit_session_not_found(target: &str) -> ! {
    eprintln!("Desktop session not found: {target}");
    std::process::exit(EXIT_UNAVAILABLE);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;

    fn metadata_fixture(id: &str) -> DesktopSession {
        DesktopSession {
            session_id: id.to_string(),
            host_id: "local".to_string(),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: "tester".to_string(),
            display_handle: NO_DISPLAY.to_string(),
            accessibility_handle: "unknown-dbus".to_string(),
            appium_endpoint: "http://127.0.0.1:4723/ah-secret".to_string(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: String::new(),
            state: DesktopSessionState::Ready,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        }
    }

    /// SEC-498: the metadata holds the Appium server's secret endpoint, so it is
    /// written `0600` into a `0700` directory, an old `0755` one is closed, and
    /// a link planted at the file's name is replaced rather than followed.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn session_metadata_is_private_and_never_follows_a_planted_link() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let base = tempfile::tempdir().expect("tempdir");
        let dir = base.path().join("metadata");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let victim = base.path().join("victim");
        std::fs::write(&victim, "untouched").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("d-meta.json")).unwrap();

        save_metadata_in(&dir, &metadata_fixture("d-meta")).expect("save");

        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        let file = dir.join("d-meta.json");
        let meta = std::fs::symlink_metadata(&file).unwrap();
        assert!(
            meta.is_file(),
            "the planted link must be replaced by a file"
        );
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
        assert!(std::fs::read_to_string(&file).unwrap().contains("ah-secret"));
    }

    /// SEC-498: the JSON a session's verbs print hides the Appium secret.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn printed_session_json_hides_the_appium_secret() {
        let mut value = serde_json::json!({
            "endpoint": "http://127.0.0.1:4723/ah-0123abcd",
            "rpcEndpoint": "local:http://127.0.0.1:4723/ah-0123abcd",
            "nested": ["x /ah-0123abcd y"],
        });
        redact_appium_secret(&mut value, "http://127.0.0.1:4723/ah-0123abcd");
        let text = value.to_string();
        assert!(!text.contains("0123abcd"), "{text}");
        assert_eq!(value["endpoint"], "http://127.0.0.1:4723/<secret>");
        assert_eq!(value["rpcEndpoint"], "local:http://127.0.0.1:4723/<secret>");

        // An endpoint without a base path has nothing to hide.
        let mut plain = serde_json::json!({ "endpoint": "http://127.0.0.1:4723" });
        redact_appium_secret(&mut plain, "http://127.0.0.1:4723");
        assert_eq!(plain["endpoint"], "http://127.0.0.1:4723");
    }

    /// SEC-498: a metadata dir others can write into is refused, not used.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_metadata_dir_others_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().expect("tempdir");
        let dir = base.path().join("metadata");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        save_metadata_in(&dir, &metadata_fixture("d-open")).expect_err("an open dir is refused");
        assert!(!dir.join("d-open.json").exists());
    }

    /// SEC-498: the Appium artifacts dir and the shared dir above it are this
    /// user's alone; a shared parent others can write into is refused.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_appium_artifacts_dir_and_its_parent_are_private() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let base = tempfile::tempdir().expect("tempdir");
        let dir = private_session_artifacts_dir(base.path(), "d-art").expect("create");
        assert_eq!(dir, base.path().join("ah-desktop-artifacts").join("d-art"));
        for level in [dir.parent().unwrap(), dir.as_path()] {
            assert_eq!(
                std::fs::metadata(level).unwrap().mode() & 0o777,
                0o700,
                "{}",
                level.display()
            );
        }

        let shared = tempfile::tempdir().expect("tempdir");
        let parent = shared.path().join("ah-desktop-artifacts");
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o1777)).unwrap();
        private_session_artifacts_dir(shared.path(), "d-art")
            .expect_err("a parent others can write into is refused");
        assert!(!parent.join("d-art").exists());
    }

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
    #[serial_test::parallel(env)]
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

    /// A display's liveness is answered for the two cases that have a socket on
    /// this machine, and **declined** for the one that does not.
    ///
    /// The declining is the point. The cheap spelling of this check — "is there
    /// a socket under `/tmp/.X11-unix/`?" — answers `Dead` for the forwarded
    /// `localhost:10.0` that ssh X-forwarding produces, because a forwarded
    /// display's listener is a TCP port on the *ssh client's* side and has no
    /// local file at all. That is the very session commit `31ad96505` fixed the
    /// classifier to stop misreading, so a liveness check that refuses it would
    /// have undone that fix under a different name. Here it answers `Unknown`,
    /// and [`with_display_liveness`] suppresses nothing for `Unknown`.
    ///
    /// Each live arm holds its listener open for the duration of the assertion:
    /// the probe `connect`s, so an unattended socket *file* is a crashed
    /// server, which is exactly the third assertion below.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_displays_liveness_is_answered_only_where_there_is_something_to_look_at() {
        let x11_dir = tempfile::tempdir().expect("X11 socket dir");
        let runtime_dir = tempfile::tempdir().expect("a session's runtime dir");
        let probe = DisplayProbe::with_x11_socket_dir(x11_dir.path().to_path_buf());
        let liveness = |handle: &str| {
            probe.liveness(
                &SessionDisplay::from_session_handle(handle).expect("handle names a display"),
            )
        };

        // --- Wayland, named absolutely: the managed case, and the only one
        // this tree writes for a session it created itself.
        let socket = runtime_dir.path().join("wayland-7");
        let listener =
            std::os::unix::net::UnixListener::bind(&socket).expect("bind the Wayland socket");
        assert_eq!(
            liveness(&socket.display().to_string()),
            DisplayLiveness::Live
        );

        // A compositor that was *killed* leaves its socket node behind with
        // nothing holding the listening end — dropping a `UnixListener` closes
        // the descriptor without unlinking the path, which is exactly that
        // state. This is the case an `exists()` check calls alive and this one
        // does not, and it is the first failure the task names ("X server
        // gone").
        drop(listener);
        assert!(socket.exists(), "the stale socket node must still be there");
        assert_eq!(
            liveness(&socket.display().to_string()),
            DisplayLiveness::Dead
        );

        // A compositor that *exited* unlinks it.
        std::fs::remove_file(&socket).expect("remove the Wayland socket");
        assert_eq!(
            liveness(&socket.display().to_string()),
            DisplayLiveness::Dead
        );

        // A bare Wayland name is *not* answered, even though resolving it
        // against this process's `XDG_RUNTIME_DIR` would be easy. The name
        // belongs to the session's runtime directory, which is not necessarily
        // the reader's — and the reader is the normal case for this field.
        assert_eq!(liveness("wayland-7"), DisplayLiveness::Unknown);

        // --- Local X11: `:N`, `:N.S` and `unix:N` all name `XN`.
        let x98 = std::os::unix::net::UnixListener::bind(x11_dir.path().join("X98"))
            .expect("bind the X display socket");
        for handle in [":98", ":98.0", "unix:98"] {
            assert_eq!(liveness(handle), DisplayLiveness::Live, "{handle}");
        }
        assert_eq!(liveness(":99"), DisplayLiveness::Dead);
        drop(x98);

        // --- Remote and forwarded X11: no local artefact, so no verdict.
        for handle in ["localhost:10.0", "host:0.0", "192.168.1.9:0", "unix:zz"] {
            assert_eq!(liveness(handle), DisplayLiveness::Unknown, "{handle}");
        }

        // --- A path that exists and is not a socket. The two kernels disagree
        // about the errno and therefore about the verdict, and the disagreement
        // is recorded here rather than smoothed over by a pre-`connect` `stat`:
        // macOS answers `ENOTSOCK` (`unp_connect`, `vp->v_type != VSOCK`) and
        // Linux folds the same fixture into `ECONNREFUSED` (`unix_find_other`,
        // `!S_ISSOCK(inode->i_mode)`). Neither is `Live`, which is the property
        // that matters — a regular file at a display's socket path is never a
        // display — and neither costs a syscall to reach.
        let regular_file = runtime_dir.path().join("wayland-not-a-socket");
        std::fs::write(&regular_file, b"not a socket").expect("plant a regular file");
        assert_eq!(
            liveness(&regular_file.display().to_string()),
            if cfg!(target_os = "linux") {
                DisplayLiveness::Dead
            } else {
                DisplayLiveness::Unknown
            },
        );

        // --- A display that is *there* and out of this process's reach.
        // `EACCES` describes the prober's credentials, never the display, so
        // suppressing on it would blind a session over a permissions accident.
        // Root can traverse a `0000` directory, so the assertion only means
        // anything for an unprivileged prober.
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let walled = runtime_dir.path().join("walled");
            std::fs::create_dir(&walled).expect("create the walled directory");
            let unreachable = walled.join("wayland-walled");
            let _live = std::os::unix::net::UnixListener::bind(&unreachable)
                .expect("bind a live display behind the wall");
            std::fs::set_permissions(&walled, PermissionsExt::from_mode(0o000))
                .expect("seal the directory");
            assert_eq!(
                liveness(&unreachable.display().to_string()),
                DisplayLiveness::Unknown,
                "a live display the prober cannot reach is not a dead display",
            );
            // Restore, or the `TempDir` cannot clean itself up.
            std::fs::set_permissions(&walled, PermissionsExt::from_mode(0o700))
                .expect("unseal the directory");
        }
    }

    /// The errno table [`connect_verdict`] implements, row by row.
    ///
    /// Asserted against the mapping directly rather than only through staged
    /// sockets, because the row this test exists for cannot be staged on both
    /// platforms: `EAGAIN` is reachable on Linux and, by construction, never on
    /// macOS.
    ///
    /// It exists because of a real defect. The first version of this probe
    /// documented the `EAGAIN` row *and used a blocking `UnixStream::connect`*,
    /// for which `AF_UNIX` can never produce that errno — the documented
    /// behaviour was unreachable rather than merely untested, and no
    /// socket-level test could have caught it because no socket-level state
    /// produces the errno under a blocking connect.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn only_an_absent_or_unlistened_socket_reads_as_a_dead_display() {
        for errno in [libc::ENOENT, libc::ECONNREFUSED] {
            assert_eq!(
                connect_verdict(errno),
                DisplayLiveness::Dead,
                "errno {errno}"
            );
        }

        for errno in [
            // The row this probe was reshaped for: a listener whose accept
            // queue is full is a *busy* display, not an absent one.
            libc::EAGAIN,
            libc::EWOULDBLOCK,
            // The prober's credentials or sandbox.
            libc::EACCES,
            libc::EPERM,
            // The path is not a socket, or could not be walked.
            libc::ENOTSOCK,
            libc::ENOTDIR,
            libc::ELOOP,
            libc::ENAMETOOLONG,
            // A signal, and the catch-all: an unanticipated errno must never
            // join the two that license suppressing a session's display.
            libc::EINTR,
            libc::EINVAL,
            libc::EAFNOSUPPORT,
            libc::EMFILE,
        ] {
            assert_eq!(
                connect_verdict(errno),
                DisplayLiveness::Unknown,
                "errno {errno}"
            );
        }

        // Not a failure: a deferred connect was already queued against a
        // listening socket. Unreachable for `AF_UNIX` on both platforms, mapped
        // so that it could never fall into the catch-all *or* the `Dead` rows.
        assert_eq!(connect_verdict(libc::EINPROGRESS), DisplayLiveness::Live);
    }

    /// The descriptor the probe connects on really is in `O_NONBLOCK`.
    ///
    /// Asserted on the flag rather than on behaviour, because the behaviour it
    /// buys cannot be staged on both platforms: what `O_NONBLOCK` removes is
    /// Linux's `unix_wait_for_peer()` sleep, and on Darwin an `AF_UNIX` connect
    /// never sleeps in the first place, so no fixture on this host can tell a
    /// blocking probe from a non-blocking one. Without this, the single line
    /// that fixes the stall would be unguarded exactly where it was written.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_probes_socket_cannot_block() {
        use std::os::fd::AsRawFd;

        let fd = nonblocking_unix_socket().expect("create the probe's socket");
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0, "F_GETFL: {}", std::io::Error::last_os_error());
        assert_ne!(
            flags & libc::O_NONBLOCK,
            0,
            "a blocking connect sleeps in unix_wait_for_peer() on a full accept queue, \
             hanging capture, actions, linux_pointer and `ah desktop session show`"
        );
    }

    /// A compositor that is alive but has stopped calling `accept()` must not
    /// be reported as a dead display, and probing it must not hang.
    ///
    /// This is the defect that reshaped the probe. `UnixStream::connect` is a
    /// *blocking* connect: on Linux, `unix_stream_connect` returns `EAGAIN` for
    /// a full accept queue only when `timeo == 0`, so a blocking prober instead
    /// sleeps in `unix_wait_for_peer()` until the listener drains — forever,
    /// for a wedged compositor — taking `capture`, `actions`, `linux_pointer`
    /// and `ah desktop session show` down with it. Both halves of the claim are
    /// asserted here: the verdict, and that the call returns.
    ///
    /// The platform split is asserted rather than hidden. Linux gives the
    /// saturated queue its own errno, so the verdict is `Unknown` and the rule
    /// is exact. macOS/BSD `unp_connect` reaches `ECONNREFUSED` both for a
    /// vnode with no socket attached and for `so_qlen >= so_qlimit`, so the two
    /// are indistinguishable through the only interface that answers "is
    /// something listening here?" without privileged introspection, and the
    /// verdict there is `Dead`. That residual is recorded on
    /// [`connect_liveness`]; it is unreachable in production because a Darwin
    /// session carries [`MACOS_DISPLAY`] and is never probed.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_listener_that_never_accepts_is_not_a_dead_display() {
        use std::os::fd::AsRawFd;

        let runtime_dir = tempfile::tempdir().expect("a session's runtime dir");
        let socket = runtime_dir.path().join("wayland-wedged");
        // A compositor that is *alive* — the socket is bound and listening —
        // and has simply stopped servicing its queue.
        let listener =
            std::os::unix::net::UnixListener::bind(&socket).expect("bind the Wayland socket");
        // Shrink the accept queue from std's hard-coded 128 so it saturates in
        // a handful of connections: filling 128 would need 128 descriptors, and
        // the default `RLIMIT_NOFILE` on macOS is 256. `listen(2)` on an
        // already-listening socket is the documented way to change a backlog,
        // and both `unix_listen` (Linux) and `solisten` (macOS) accept it. Four
        // rather than one, because the `Live` precondition below leaves an
        // entry of its own — an accept queue is only drained by `accept`, and
        // closing the *client* end does not dequeue it.
        assert_eq!(
            unsafe { libc::listen(listener.as_raw_fd(), 4) },
            0,
            "shrink the accept queue: {}",
            std::io::Error::last_os_error()
        );

        let probe = DisplayProbe::with_x11_socket_dir(runtime_dir.path().join("no-x11-here"));
        let display = SessionDisplay::from_session_handle(&socket.display().to_string())
            .expect("the handle names a display");

        // While the queue has room the display reads `Live` — so the `Unknown`
        // below is produced by saturation and not by the fixture being broken.
        assert_eq!(probe.liveness(&display), DisplayLiveness::Live);

        // Saturate it. Every client is held, because an entry is only removed
        // from the queue by `accept`, which never comes.
        let mut queued = Vec::new();
        let saturated = loop {
            match nonblocking_connect(&socket) {
                Ok(client) => queued.push(client),
                Err(errno) => break errno,
            }
            assert!(queued.len() < 256, "the accept queue never saturated");
        };
        assert!(
            !queued.is_empty(),
            "the listener refused even its first client"
        );

        let started = std::time::Instant::now();
        let verdict = probe.liveness(&display);
        let elapsed = started.elapsed();
        // The blocking connect this replaced would not return at all here.
        assert!(
            elapsed < Duration::from_secs(5),
            "the probe stalled on a wedged compositor for {elapsed:?}"
        );

        if cfg!(target_os = "linux") {
            assert_eq!(
                saturated,
                libc::EAGAIN,
                "Linux gives a full queue its own errno"
            );
            assert_eq!(
                verdict,
                DisplayLiveness::Unknown,
                "a busy compositor is not an absent one"
            );
        } else {
            assert_eq!(
                saturated,
                libc::ECONNREFUSED,
                "macOS folds a full queue into the stale-node errno"
            );
            assert_eq!(
                verdict,
                DisplayLiveness::Dead,
                "the recorded macOS residual: `connect(2)` cannot separate the two"
            );
        }
    }

    /// Open one client connection to `socket` **without blocking**, keeping the
    /// descriptor so the connection stays on the listener's accept queue.
    ///
    /// Deliberately not routed through the code under test, and deliberately
    /// non-blocking for the same reason the code under test is: on Linux a
    /// blocking client that meets a full accept queue sleeps in
    /// `unix_wait_for_peer()` until somebody calls `accept`, so a test that
    /// saturated the queue with `UnixStream::connect` would hang itself on
    /// precisely the kernel path it exists to prove the probe no longer takes.
    #[cfg(unix)]
    fn nonblocking_connect(socket: &Path) -> Result<std::os::fd::OwnedFd, i32> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;

        let path = socket.as_os_str().as_bytes();
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        assert!(
            path.len() < addr.sun_path.len(),
            "the fixture path must fit in sun_path"
        );
        for (slot, byte) in addr.sun_path.iter_mut().zip(path) {
            *slot = *byte as libc::c_char;
        }
        let addr_len = (std::mem::size_of::<libc::sockaddr_un>() - addr.sun_path.len()
            + path.len()
            + 1) as libc::socklen_t;

        let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        assert!(raw >= 0, "socket(2): {}", std::io::Error::last_os_error());
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        assert!(
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0,
            "fcntl(F_SETFL): {}",
            std::io::Error::last_os_error()
        );
        let connected = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                std::ptr::from_ref(&addr).cast::<libc::sockaddr>(),
                addr_len,
            )
        };
        if connected == 0 {
            return Ok(fd);
        }
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }

    /// The rule [`load_metadata`] applies: a session whose display is provably
    /// gone comes back with its handle reduced to [`NO_DISPLAY`] and its state
    /// demoted to `Degraded`, and every other session comes back untouched.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_whose_display_died_is_reported_degraded_and_blind() {
        let x11_dir = tempfile::tempdir().expect("X11 socket dir");
        let runtime_dir = tempfile::tempdir().expect("a session's runtime dir");
        let probe = DisplayProbe::with_x11_socket_dir(x11_dir.path().to_path_buf());
        let session = |handle: &str, state: DesktopSessionState| DesktopSession {
            session_id: "d-liveness".to_string(),
            host_id: "local".to_string(),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: "tester".to_string(),
            display_handle: handle.to_string(),
            accessibility_handle: "unknown-dbus".to_string(),
            appium_endpoint: String::new(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: String::new(),
            state,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        };

        let dead = runtime_dir.path().join("wayland-dead").display().to_string();
        let degraded = with_display_liveness(session(&dead, DesktopSessionState::Ready), &probe);
        assert_eq!(degraded.display_handle, NO_DISPLAY);
        assert_eq!(degraded.state, DesktopSessionState::Degraded);

        // A live display is left exactly as persisted.
        let live_path = runtime_dir.path().join("wayland-live");
        let _listener =
            std::os::unix::net::UnixListener::bind(&live_path).expect("bind the Wayland socket");
        let live = live_path.display().to_string();
        assert_eq!(
            with_display_liveness(session(&live, DesktopSessionState::Ready), &probe),
            session(&live, DesktopSessionState::Ready)
        );

        // The forwarded display is the regression this must not cause: nothing
        // local can prove it dead, so nothing about it is changed.
        assert_eq!(
            with_display_liveness(
                session("localhost:10.0", DesktopSessionState::Ready),
                &probe
            ),
            session("localhost:10.0", DesktopSessionState::Ready)
        );

        // Sessions that never had a display are not probed and not demoted.
        for handle in [NO_DISPLAY, MACOS_DISPLAY, ""] {
            assert_eq!(
                with_display_liveness(session(handle, DesktopSessionState::Ready), &probe),
                session(handle, DesktopSessionState::Ready),
                "{handle}"
            );
        }

        // Only `Ready` is demoted. `Starting` may simply not have brought its
        // display up yet, and the other two already say at least as much — but
        // the handle is suppressed regardless, because no state makes a dead
        // display usable.
        for state in [
            DesktopSessionState::Starting,
            DesktopSessionState::Degraded,
            DesktopSessionState::Stopped,
        ] {
            let checked = with_display_liveness(session(&dead, state.clone()), &probe);
            assert_eq!(checked.display_handle, NO_DISPLAY, "{state:?}");
            assert_eq!(checked.state, state, "{state:?}");
        }
    }

    /// The *wiring*: the suppression reaches a consumer through the loader they
    /// already call, without any of them being changed.
    ///
    /// [`load_metadata_raw`] is the control. A test that only asserted the
    /// degraded shape could pass with the liveness call deleted from
    /// [`load_metadata`] if the fixture were wrong; asserting that the *same
    /// file* reads back verbatim through the raw loader and suppressed through
    /// the checked one pins which loader does what — and pins that writers,
    /// which go through the raw one, cannot persist the suppression.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_session_env)]
    fn the_loader_consumers_call_hands_them_the_suppressed_handle() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{MetadataDirGuard, X11SocketDirGuard};

        let _metadata = MetadataDirGuard::new();
        let _x11 = X11SocketDirGuard::new();

        let persisted = DesktopSession {
            session_id: "d-dead-display".to_string(),
            host_id: "local".to_string(),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: "tester".to_string(),
            // Local, and provably absent: the guard above owns the directory
            // this resolves under, and nothing has bound `X98` in it.
            display_handle: ":98".to_string(),
            accessibility_handle: "unknown-dbus".to_string(),
            appium_endpoint: String::new(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: String::new(),
            state: DesktopSessionState::Ready,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        };
        save_metadata(&persisted).expect("plant the session metadata");

        let raw = load_metadata_raw("d-dead-display")
            .expect("raw load")
            .expect("metadata file exists");
        assert_eq!(raw, persisted, "the raw loader must hand back the file");

        let checked = load_metadata("d-dead-display")
            .expect("checked load")
            .expect("metadata file exists");
        assert_eq!(
            checked.display_handle, NO_DISPLAY,
            "a consumer was handed a display that is not there"
        );
        assert_eq!(checked.state, DesktopSessionState::Degraded);

        // And with the display actually up, the same file reads back verbatim.
        let _listener = _x11.listen(98);
        assert_eq!(
            load_metadata("d-dead-display")
                .expect("checked load")
                .expect("metadata file exists"),
            persisted,
            "a live display must survive the check untouched"
        );
    }

    /// The *other* direction of the loader split, and the one nothing guarded:
    /// a writer must never persist the suppression.
    ///
    /// [`the_loader_consumers_call_hands_them_the_suppressed_handle`] pins that
    /// readers see the suppressed handle. That test passes just as happily if
    /// [`apply_bind`] is pointed at [`load_metadata`] too — and then binding a
    /// platform account while the display happened to be down would read `:98`,
    /// rewrite it to [`NO_DISPLAY`] and `save_metadata` the result, destroying
    /// the recorded handle *permanently*. A transient, self-correcting
    /// observation would have become a fact on disk that no display coming back
    /// can undo, because nothing ever writes the handle again.
    ///
    /// So this drives the real `apply_bind` against a session whose display is
    /// provably absent, and asserts the *file*: the handle and the state must
    /// come through untouched, the bind must still have been applied (so the
    /// test cannot pass by `apply_bind` having done nothing), and bringing the
    /// display back must make a consumer see `:98` again — which is only
    /// possible if it was still there to see.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_session_env)]
    fn binding_a_session_whose_display_is_down_must_not_erase_its_display() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{MetadataDirGuard, X11SocketDirGuard};

        let _metadata = MetadataDirGuard::new();
        let x11 = X11SocketDirGuard::new();

        let persisted = DesktopSession {
            session_id: "d-bind-blind".to_string(),
            host_id: "local".to_string(),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: "tester".to_string(),
            // Local, and provably absent: the guard owns the directory this
            // resolves under, and nothing has bound `X98` in it.
            display_handle: ":98".to_string(),
            accessibility_handle: "unknown-dbus".to_string(),
            appium_endpoint: String::new(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: String::new(),
            state: DesktopSessionState::Ready,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        };
        save_metadata(&persisted).expect("plant the session metadata");

        // The precondition the whole test turns on: as of right now, a *reader*
        // is told this session is blind.
        assert_eq!(
            load_metadata("d-bind-blind")
                .expect("checked load")
                .expect("metadata file exists")
                .display_handle,
            NO_DISPLAY,
        );

        let bound = apply_bind(&SessionBindArgs {
            session: "d-bind-blind".to_string(),
            platform: "imessage".to_string(),
            account: "tester@example.com".to_string(),
            display_name: None,
            platform_account: None,
            locale: None,
            timezone: None,
            hostname_suffix: None,
            json: false,
        })
        .expect("bind a platform account");
        assert_eq!(
            bound.display_handle, ":98",
            "the bind rewrote the display it was handed"
        );
        assert_eq!(bound.state, DesktopSessionState::Ready);

        let on_disk = load_metadata_raw("d-bind-blind")
            .expect("raw load")
            .expect("metadata file exists");
        assert_eq!(
            on_disk.display_handle, ":98",
            "a display that was merely down at bind time was persisted away"
        );
        assert_eq!(on_disk.state, DesktopSessionState::Ready);
        assert_eq!(
            on_disk.platform_bindings.len(),
            1,
            "the bind must actually have been written, or this proves nothing"
        );

        // And because the file kept the handle, the display coming back is
        // enough — no second mechanism has to repair anything.
        let _listener = x11.listen(98);
        assert_eq!(
            load_metadata("d-bind-blind")
                .expect("checked load")
                .expect("metadata file exists")
                .display_handle,
            ":98",
        );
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
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn killing_a_session_tears_down_its_remote_view_surface() {
        let _env = crate::test_env::EnvSnapshot::take();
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
            .reliable_output()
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
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn unregistering_a_session_tears_down_its_remote_view_surface() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// SEC-522: ids carry randomness, not the creation time. At the base two ids
    /// minted in the same millisecond were equal, and consecutive ids shared
    /// their leading digits (the timestamp's high bits).
    #[test]
    fn session_ids_are_random_not_timestamps() {
        let ids: Vec<String> = (0..2000).map(|_| new_session_id()).collect();
        let distinct: std::collections::BTreeSet<&String> = ids.iter().collect();
        assert_eq!(distinct.len(), ids.len(), "two session ids collided");
        for id in &ids {
            assert!(id.starts_with("d-") && id.len() == 14, "{id}");
            assert!(id[2..].bytes().all(|c| c.is_ascii_hexdigit()), "{id}");
        }
        // A v7 prefix minted in one burst shares its first 6 hex digits
        // (~4.6 hours of milliseconds); random ids almost never do.
        let shared_prefix = ids.windows(2).filter(|w| w[0][2..8] == w[1][2..8]).count();
        assert!(
            shared_prefix < 5,
            "{shared_prefix} consecutive ids share a time prefix"
        );
    }

    /// SEC-520: a session that does not exist is an error the caller handles, not
    /// a process exit. The same resolution runs inside the macOS daemon, where
    /// the exit ended the daemon for every client. (At the base this test's
    /// own process exited with status 69 at the first call.)
    #[tokio::test]
    #[serial_test::serial(env, desktop_session_env)]
    async fn a_missing_session_is_an_error_not_a_process_exit() {
        let _env = crate::test_env::EnvSnapshot::take();
        let dir = tempfile::tempdir().expect("tempdir");
        // SAFETY: serialised with every environment-touching test.
        unsafe {
            std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", dir.path());
            std::env::remove_var(EntityKind::Desktop.env_var());
            std::env::set_var("AH_DESKTOP_SESSION_BACKEND", "mock");
        }
        let missing = |result: Result<DesktopTargetSession>| -> String {
            let error = result.expect_err("a missing session must be an error");
            let unavailable = error
                .downcast_ref::<DesktopSessionUnavailable>()
                .expect("the error is the typed one `main` maps to EX_UNAVAILABLE");
            unavailable.to_string()
        };

        let named = missing(resolve_existing_target_session(
            Some("d-nope"),
            DEFAULT_APPIUM_ENDPOINT,
        ));
        assert!(named.contains("d-nope"), "{named}");
        let named = missing(
            resolve_or_create_target_session(Some("d-nope2"), false, DEFAULT_APPIUM_ENDPOINT).await,
        );
        assert!(named.contains("d-nope2"), "{named}");
        unsafe { std::env::set_var(EntityKind::Desktop.env_var(), "d-gone") };
        let from_env = missing(resolve_existing_target_session(
            None,
            DEFAULT_APPIUM_ENDPOINT,
        ));
        assert!(from_env.contains("d-gone"), "{from_env}");
        unsafe { std::env::remove_var(EntityKind::Desktop.env_var()) };
        let none = missing(resolve_existing_target_session(
            None,
            DEFAULT_APPIUM_ENDPOINT,
        ));
        assert!(none.contains("No desktop session"), "{none}");
        assert_eq!(DesktopSessionUnavailable::EXIT_STATUS, 69);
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
    #[serial_test::serial(env)]
    async fn bind_creates_metadata_file_and_show_reads_it() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::serial(env)]
    async fn bind_appends_to_existing_session() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::serial(env)]
    async fn bind_requires_locale_and_timezone_for_fingerprint() {
        let _env = crate::test_env::EnvSnapshot::take();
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
