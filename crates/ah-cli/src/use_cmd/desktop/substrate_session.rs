// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The desktop session lifecycle and asynchronous recordings on the GuiAssert
//! desktop substrate (GuiAssert Desktop Substrate, GA5a steps 1 and 2).
//!
//! Spec: `specs/Computer-Use/GuiAssert-Substrate.md` § "Sessions" and the
//! `session …` / `record-start` rows of § "Verb mapping".
//!
//! # Who owns what
//!
//! GuiAssert **executes**: `session-start` brings the desktop up (a private
//! headless compositor or X server with its own buses), `session-info` /
//! `session-list` read its state, `session-stop` ends it, and
//! `record-start` / `record-stop` run a recorder in it.
//!
//! Agent Harbor keeps the **policy**, exactly as for a native session:
//!
//! * the `sessionId` (`d-…`), which is also the GuiAssert session's `--name`,
//!   so the two ids coincide for an isolated session (a `local` session is
//!   GuiAssert's reserved `host` session, which Agent Harbor never stops);
//! * the registry entry under the automation-session runtime directory
//!   (`ah_automation_sessions`), which is what `--session`, friendly names,
//!   `attach`, the process-tree owner walk and the unique-session fallback
//!   resolve against. Its `rpc_endpoint` is `guiassert:<GuiAssert id>` and its
//!   `profile` is `guiassert`;
//! * the `DesktopSession` metadata file (`displayHandle` and
//!   `accessibilityHandle` filled from `Session.env`);
//! * the lifecycle host process, which now runs only policy: the idle reaper,
//!   owner tracking and remote-view teardown, and the final `session-stop`
//!   when the Agent Harbor session ends however it ends (`kill`, the reaper,
//!   SIGTERM, or the entry removed).
//!
//! # The two state directories
//!
//! GuiAssert's own session records live in its state directory
//! (`AH_GUIASSERT_STATE_DIR`, by default `guiassert/` under Agent Harbor's
//! desktop session metadata directory), and Agent Harbor's registry is
//! separate. The registry is the authority for *which Agent Harbor sessions
//! exist and who owns them*; GuiAssert's records are the authority for *the
//! state of the desktop*. `list` and `info` therefore join the two: a
//! registry entry whose GuiAssert session is in `error` is reported `dead`
//! (never running), and one whose GuiAssert session is gone is reported
//! `stopped`. Agent Harbor never reads or writes GuiAssert's state directory
//! itself.
//!
//! # A lifecycle host that dies without its teardown
//!
//! The GuiAssert session is `detached`, so a lifecycle host killed with
//! `SIGKILL` (or a `session new` killed before its host took over) would leave
//! it running with nothing left to stop it: the registry drops the dead
//! host's entry silently. Whoever is responsible for stopping a GuiAssert
//! session therefore records itself first, in an owner record in Agent
//! Harbor's private GuiAssert directory (see [`private_state_dir`]): `session
//! new` right after `session-start`, and the host, before it registers, in its
//! place. A record whose process is gone is an orphan, and
//! [`reap_orphaned_desktops`] stops its desktop (`session list`, `session new`
//! and `session kill` run it, as they sweep orphaned remote views).
//!
//! # Recordings
//!
//! GuiAssert's recording ids replace the native single host-global
//! recording: `record-start` prints the id, and `record-stop` stops the
//! named one or, with no id, the only recording in progress in the targeted
//! session. GuiAssert's `recordings` is the record of which recordings are in
//! progress, so Agent Harbor keeps no recorder state of its own; the capture
//! manifest it prints is its own, with the duration GuiAssert measured from
//! the finalized file (change request C12).

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout

use std::time::Duration;

use ah_automation_sessions::{Entity, EntityKind, NewEntity, Registry};
use ah_desktop_guiassert::contract::{
    Lifetime, Recording, RecordingState, Session, SessionKind, SessionState,
};
use ah_desktop_guiassert::requests::{CaptureTarget, SessionStartRequest};
use ah_desktop_guiassert::{GuiAssert, GuiAssertError, HOST_SESSION};
use ah_domain_types::desktop_session::{
    DesktopSession, DesktopSessionState, ExecutionMode, RemoteView, RemoteViewState,
};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::session::{
    CreateDesktopSessionOptions, DEFAULT_APPIUM_ENDPOINT, DesktopSessionBackend,
    GUIASSERT_ENDPOINT_PREFIX, GUIASSERT_PROFILE, InternalSessionHostArgs, NewSessionArgs,
    guiassert_session_of,
};
use super::substrate::{blocking, in_session};

/// How often the lifecycle host asks GuiAssert whether the session still
/// exists (a session stopped behind Agent Harbor's back ends the host).
const HOST_LIVENESS_INTERVAL: Duration = Duration::from_secs(5);

/// The lifecycle host's policy tick (the idle reaper's resolution).
const HOST_TICK: Duration = Duration::from_millis(250);

/// The GuiAssert features a running session needs for the `ah desktop`
/// verbs; any of them `degraded` or `unavailable` makes `info` report the
/// session `degraded` (spec § "Sessions").
const NEEDED_FEATURES: &[&str] = &[
    "tree-read",
    "keyboard-input",
    "pointer-input",
    "display-capture",
];

// ---------------------------------------------------------------------------
// session new
// ---------------------------------------------------------------------------

/// The GuiAssert session kind for Agent Harbor's
/// `AH_DESKTOP_SESSION_BACKEND` (spec, the `session new` row): `real` (the
/// Linux default) is an isolated `headless` session; `local` is GuiAssert's
/// reserved `host` session, attached and never started (`None`); `mock` is
/// Agent Harbor's own fixture tree, which the GuiAssert substrate never
/// answers from.
fn session_kind(backend: DesktopSessionBackend) -> Result<Option<SessionKind>> {
    match backend {
        DesktopSessionBackend::Real => Ok(Some(SessionKind::Headless)),
        DesktopSessionBackend::Local => Ok(None),
        DesktopSessionBackend::Mock => bail!(
            "AH_DESKTOP_SESSION_BACKEND=mock is Agent Harbor's native fixture session; the \
             GuiAssert desktop substrate does not answer from it (select `--substrate native`, \
             or unset AH_DESKTOP_SESSION_BACKEND for an isolated GuiAssert session)"
        ),
    }
}

/// `ah desktop session new` on the GuiAssert substrate.
pub(crate) async fn run_new(ga: &GuiAssert, args: &NewSessionArgs) -> Result<()> {
    let kind = session_kind(DesktopSessionBackend::from_env())?;
    reap_orphaned_desktops();
    if let Some(scale) = args.scale {
        if !(scale.is_finite() && scale > 0.0) {
            bail!("--scale must be a positive number");
        }
    }
    if matches!((args.width, args.height), (Some(0), _) | (_, Some(0))) {
        bail!("--width and --height must be positive");
    }
    if kind.is_none() && args.has_guiassert_display_options() {
        bail!(
            "--width, --height, --scale and --vnc start a desktop; a `local` session \
             (AH_DESKTOP_SESSION_BACKEND=local) attaches to your own desktop instead"
        );
    }
    let idle_timeout = Duration::from_secs(super::session::resolve_requested_idle_timeout(
        args.idle_timeout,
    )?);
    super::session::ensure_unique_name(args.name.as_deref())?;
    let id = super::session::new_session_id();

    let session = match kind {
        Some(kind) => {
            let request = SessionStartRequest {
                name: Some(id.clone()),
                size: args.width.zip(args.height),
                scale: args.scale,
                lifetime: Lifetime::Detached,
                vnc: args.vnc,
                ..SessionStartRequest::new(kind)
            };
            let starter = ga.clone();
            blocking(move || starter.session_start(&request)).await?
        }
        None => {
            let reader = ga.clone();
            blocking(move || reader.session_info(HOST_SESSION)).await?
        }
    };
    let started = kind.is_some();
    if started {
        // Until the host takes over, this process is the one that has to stop
        // the desktop; if it dies first, the record makes it an orphan.
        record_owner(&id, &session.id);
    }
    if let Err(error) = check_started_session(&session, if started { &id } else { HOST_SESSION }) {
        if started {
            let _ = stop_desktop_with(ga, &session.id);
            forget_session(&id, &session.id);
        }
        return Err(error);
    }

    let options = CreateDesktopSessionOptions {
        name: args.name.clone(),
        idle_timeout,
        endpoint: DEFAULT_APPIUM_ENDPOINT.to_string(),
        guiassert_session: Some(session.id.clone()),
    };
    let entity = match super::session::register_through_lifecycle_host(&id, &options).await {
        Ok(entity) => entity,
        Err(error) => {
            // The host never took the session over, so nothing else would
            // ever stop the desktop GuiAssert started for it.
            if started {
                let _ = stop_desktop_with(ga, &session.id);
                forget_session(&id, &session.id);
            }
            return Err(error);
        }
    };

    if args.start_shell {
        super::session::print_shell_banner(&entity);
        std::process::exit(super::session::spawn_session_shell(&entity)?);
    }
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&session_record(&entity, Some(&session), None))?
        );
    } else {
        println!("{}", entity.id);
    }
    Ok(())
}

/// The policy checks on a session GuiAssert just started (or the `host`
/// session a `local` one attaches to): it is the one asked for, it is
/// running (C10), and its VNC endpoint, if any, is on loopback only.
fn check_started_session(session: &Session, expected_id: &str) -> Result<()> {
    if session.id != expected_id {
        bail!(
            "GuiAssert started session `{}` for Agent Harbor session `{expected_id}`",
            session.id
        );
    }
    if session.state != SessionState::Running {
        bail!(
            "GuiAssert session `{}` is {:?}{}, not running",
            session.id,
            session.state,
            session.state_reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default()
        );
    }
    if let Some(vnc) = &session.vnc {
        if !is_loopback_host(&vnc.host) {
            bail!(
                "GuiAssert session `{}` exposes VNC on `{}`, which is not a loopback address; \
                 Agent Harbor accepts loopback VNC endpoints only",
                session.id,
                vnc.host
            );
        }
    }
    Ok(())
}

/// Whether `host` names the loopback interface (`127.0.0.0/8`, `::1`, or
/// `localhost`).
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    bare.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

// ---------------------------------------------------------------------------
// The lifecycle host
// ---------------------------------------------------------------------------

/// `ah desktop internal-session-host --guiassert-session <id>`: Agent
/// Harbor's policy for a GuiAssert session (see the module docs).
pub(crate) async fn run_host(args: &InternalSessionHostArgs, guiassert_id: &str) -> Result<()> {
    let ga = super::substrate::binding()?.ok_or_else(|| {
        anyhow!("internal-session-host --guiassert-session needs --substrate guiassert")
    })?;
    let registry = Registry::open(EntityKind::Desktop)?;
    let reader = ga.clone();
    let id = guiassert_id.to_string();
    let session = blocking(move || reader.session_info(&id)).await?;
    if session.state != SessionState::Running {
        bail!(
            "GuiAssert session `{guiassert_id}` is {:?}, not running",
            session.state
        );
    }

    let artifacts_dir = super::session::desktop_session_artifacts_dir(&args.id);
    std::fs::create_dir_all(&artifacts_dir)
        .with_context(|| format!("create desktop artifacts dir {}", artifacts_dir.display()))?;
    super::session::save_metadata(&session_metadata(
        &args.id,
        &session,
        &artifacts_dir.display().to_string(),
    ))?;
    let metadata_path = super::session::metadata_path(&args.id);

    let self_ref = super::session::self_process_ref()?;
    // From here on this host stops the desktop (see the module docs).
    if guiassert_id != HOST_SESSION {
        record_owner(&args.id, guiassert_id);
    }
    let entity = match registry.register(NewEntity {
        id: args.id.clone(),
        name: args.name.clone(),
        profile: GUIASSERT_PROFILE.to_string(),
        pid: self_ref.pid,
        pid_start_time: self_ref.start_time,
        owner_pid: args.owner_pid,
        owner_pid_start_time: args.owner_pid_start_time,
        rpc_endpoint: Some(format!("{GUIASSERT_ENDPOINT_PREFIX}{guiassert_id}")),
        idle_timeout: Duration::from_secs(args.idle_timeout),
    }) {
        Ok(entity) => entity,
        Err(error) => {
            // `session new` still owns the start and stops it.
            let _ = std::fs::remove_file(&metadata_path);
            return Err(error.into());
        }
    };

    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("install desktop lifecycle SIGTERM handler")?;
    let mut last_liveness = std::time::Instant::now();
    loop {
        #[cfg(unix)]
        let terminating = tokio::select! {
            _ = tokio::time::sleep(HOST_TICK) => false,
            _ = sigterm.recv() => true,
        };
        #[cfg(not(unix))]
        let terminating = {
            tokio::time::sleep(HOST_TICK).await;
            false
        };
        if terminating {
            break;
        }
        let Some(current) = registry.get(&entity.id)? else {
            break;
        };
        if super::session::should_reap(&current) {
            break;
        }
        if last_liveness.elapsed() >= HOST_LIVENESS_INTERVAL {
            last_liveness = std::time::Instant::now();
            let reader = ga.clone();
            let id = guiassert_id.to_string();
            // A session stopped behind Agent Harbor's back has ended; any
            // other answer (an `error` state included) keeps the entry, so
            // `list` and `info` report it, and `kill` cleans it up.
            if let Err(GuiAssertError::NotFound { .. }) =
                blocking(move || reader.session_info(&id)).await
            {
                break;
            }
        }
    }

    // Every way out of the loop ends the Agent Harbor session, so its
    // registry entry, its remote view and its desktop end here too.
    let _ = registry.remove(&entity.id);
    super::session::teardown_session_remote_view(&entity.id);
    match stop_desktop_with(&ga, guiassert_id) {
        // Only a desktop known to be stopped forgets its owner record; one
        // that could not be stopped stays an orphan for the next sweep.
        Ok(()) => forget_session(&entity.id, guiassert_id),
        Err(error) => eprintln!("warning: stopping GuiAssert session {guiassert_id}: {error:#}"),
    }
    let _ = std::fs::remove_file(&metadata_path);
    Ok(())
}

// ---------------------------------------------------------------------------
// Owner records and orphaned desktops
// ---------------------------------------------------------------------------

/// Agent Harbor's private directory for its own GuiAssert-substrate state
/// (owner records and remembered pointer positions), under the desktop
/// session metadata directory. It is created `0700`, and it is used only when
/// it is a real directory (not a symlink) owned by this user, so another
/// local user can neither read it nor plant records in it (the metadata
/// directory's default is under the shared temporary directory). `None` when
/// that does not hold; every caller treats the state as best-effort.
pub(crate) fn private_state_dir() -> Option<std::path::PathBuf> {
    let dir = super::session::metadata_dir().join("guiassert-ah");
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
        let meta = std::fs::symlink_metadata(&dir).ok()?;
        let private = meta.file_type().is_dir()
            && meta.uid() == nix::unistd::geteuid().as_raw()
            && meta.permissions().mode() & 0o077 == 0;
        private.then_some(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }
}

/// Whether `id` can name a file in [`private_state_dir`]: a plain name of
/// GuiAssert's session-id alphabet.
pub(crate) fn plain_file_stem(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The owner record of Agent Harbor session `ah_id`.
fn owner_record_path(ah_id: &str) -> Option<std::path::PathBuf> {
    if !plain_file_stem(ah_id) {
        return None;
    }
    Some(private_state_dir()?.join(format!("owner-{ah_id}.json")))
}

/// Record that this process is the one that stops GuiAssert session
/// `guiassert_id` (Agent Harbor session `ah_id`). Best-effort: without the
/// record a crash leaves the orphan for an operator, as before.
fn record_owner(ah_id: &str, guiassert_id: &str) {
    let (Some(path), Ok(me)) = (owner_record_path(ah_id), super::session::self_process_ref())
    else {
        return;
    };
    let record = json!({
        "agentHarborSession": ah_id,
        "guiassertSession": guiassert_id,
        "pid": me.pid,
        "pidStartTime": me.start_time,
    });
    // Written beside, then renamed over, so a reader never sees half a record.
    let partial = path.with_extension("json.partial");
    if std::fs::write(&partial, record.to_string()).is_ok() {
        let _ = std::fs::rename(&partial, &path);
    }
}

/// Forget Agent Harbor session `ah_id`, whose GuiAssert session
/// `guiassert_id` is stopped: its owner record and remembered pointer.
fn forget_session(ah_id: &str, guiassert_id: &str) {
    if let Some(path) = owner_record_path(ah_id) {
        let _ = std::fs::remove_file(path);
    }
    super::substrate_pacing::forget_pointer(guiassert_id);
}

/// The orphans among the owner records in `dir`: `(ah_id, guiassert_id)` of
/// every record whose recorded process is no longer the one alive under that
/// pid. Pure but for reading `dir` and the process table, for testing.
fn orphaned_records(dir: &std::path::Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?;
            if !(name.starts_with("owner-") && name.ends_with(".json")) {
                return None;
            }
            let record: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            let ah_id = record.get("agentHarborSession")?.as_str()?.to_string();
            let guiassert_id = record.get("guiassertSession")?.as_str()?.to_string();
            let owner = ah_automation_sessions::ProcessRef {
                pid: u32::try_from(record.get("pid")?.as_u64()?).ok()?,
                start_time: record.get("pidStartTime")?.as_u64()?,
            };
            let ours = name == format!("owner-{ah_id}.json");
            (ours && guiassert_id != HOST_SESSION && !ah_automation_sessions::process_alive(owner))
                .then_some((ah_id, guiassert_id))
        })
        .collect()
}

/// Stop the desktop of every GuiAssert session whose Agent Harbor owner died
/// without stopping it (see the module docs), and forget it. Starts no
/// GuiAssert process when there is no orphan, so the native substrate pays
/// nothing for it. Returns the Agent Harbor session ids it reaped.
pub(crate) fn reap_orphaned_desktops() -> Vec<String> {
    let Some(dir) = private_state_dir() else {
        return Vec::new();
    };
    let orphans = orphaned_records(&dir);
    if orphans.is_empty() {
        return Vec::new();
    }
    let Ok(ga) = super::substrate::teardown_binding() else {
        return Vec::new();
    };
    let mut reaped = Vec::new();
    for (ah_id, guiassert_id) in orphans {
        if stop_desktop_with(&ga, &guiassert_id).is_ok() {
            forget_session(&ah_id, &guiassert_id);
            let _ = std::fs::remove_file(super::session::metadata_path(&ah_id));
            reaped.push(ah_id);
        }
    }
    reaped
}

/// Agent Harbor's `DesktopSession` metadata for a GuiAssert session.
fn session_metadata(id: &str, session: &Session, artifacts_dir: &str) -> DesktopSession {
    DesktopSession {
        session_id: id.to_string(),
        host_id: gethostname::gethostname().to_string_lossy().to_string(),
        execution_mode: if session.kind == SessionKind::Host {
            ExecutionMode::CurrentUser
        } else {
            ExecutionMode::IsolatedExecutorSession
        },
        owner_account: std::env::var("USER").unwrap_or_else(|_| "agent".to_string()),
        display_handle: display_handle(session),
        accessibility_handle: accessibility_handle(session),
        // There is no Appium service: the session's automation endpoint is
        // the GuiAssert session.
        appium_endpoint: format!("{GUIASSERT_ENDPOINT_PREFIX}{}", session.id),
        remote_view: RemoteView {
            provider: "rustdesk".to_string(),
            state: RemoteViewState::Stopped,
        },
        artifacts_dir: artifacts_dir.to_string(),
        state: DesktopSessionState::Ready,
        platform_account: None,
        platform_bindings: Vec::new(),
        fingerprint: None,
    }
}

/// `displayHandle` from `Session.env` (spec § "Sessions"): the Wayland
/// display as an absolute socket path (the session has its own runtime
/// directory, so a bare `wayland-N` would be resolved against the wrong
/// one), else the X display, else Agent Harbor's no-display sentinel.
fn display_handle(session: &Session) -> String {
    let env = &session.env;
    if let Some(wayland) = env.get("WAYLAND_DISPLAY").filter(|v| !v.is_empty()) {
        if wayland.starts_with('/') {
            return wayland.clone();
        }
        if let Some(runtime) = env.get("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            return std::path::Path::new(runtime).join(wayland).display().to_string();
        }
        return wayland.clone();
    }
    if let Some(x11) = env.get("DISPLAY").filter(|v| !v.is_empty()) {
        return x11.clone();
    }
    super::session::NO_DISPLAY.to_string()
}

/// `accessibilityHandle` from `Session.env`: the AT-SPI bus, else the
/// session bus that hosts it.
fn accessibility_handle(session: &Session) -> String {
    ["AT_SPI_BUS_ADDRESS", "DBUS_SESSION_BUS_ADDRESS"]
        .iter()
        .find_map(|key| session.env.get(*key).filter(|v| !v.is_empty()).cloned())
        .unwrap_or_else(|| format!("{GUIASSERT_ENDPOINT_PREFIX}{}", session.id))
}

// ---------------------------------------------------------------------------
// Agent-owned sessions (`ah agent start --with-desktop`)
// ---------------------------------------------------------------------------

/// The desktop of an agent-owned Agent Harbor session on the GuiAssert
/// substrate (spec § "Sessions"), held by the `ah agent start` process for as
/// long as the agent runs.
///
/// GuiAssert starts it as a `--lifetime owner` session on a serve daemon that
/// is this process's own `--stdio` child ([`super::substrate::owner_binding`]),
/// so its lifetime is bound three ways:
///
/// * an orderly end (the agent exits, an error unwinds) drops this value,
///   which removes the registry entry, stops the desktop and shuts the
///   daemon down;
/// * this process killed outright (`SIGKILL`) closes the daemon's standard
///   input, and GuiAssert stops every owner session of the closed connection
///   (GuiAssert spec §8.7);
/// * should the daemon die with it before it can, the owner record names
///   this process, so the next orphan sweep ([`reap_orphaned_desktops`])
///   stops the desktop.
///
/// Agent Harbor keeps the policy as for `session new`: the `sessionId` (also
/// the GuiAssert session's name), the registry entry (owned by this process,
/// never idle-reaped) and the `DesktopSession` metadata.
pub(crate) struct AgentOwnedDesktop {
    ga: GuiAssert,
    ah_id: String,
    session: Session,
    /// Whether GuiAssert started a desktop for it (`false` for a `local`
    /// session, which attaches to `host` and never stops it).
    started: bool,
    registered: bool,
    metadata_path: Option<std::path::PathBuf>,
}

/// The environment an agent-owned session hands to the agent: the
/// variables to set and the ones the agent must not inherit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentDesktopEnv {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
}

/// Where the agent's own `ah desktop` processes (its desktop MCP server
/// among them) must look for the state this session lives in. Pinned in the
/// agent's environment because `Session.env` replaces `XDG_RUNTIME_DIR` (and
/// with it the default registry directory) with the session's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentDesktopState {
    pub registry_dir: Option<std::path::PathBuf>,
    pub metadata_dir: std::path::PathBuf,
    pub guiassert_state_dir: Option<std::path::PathBuf>,
    /// `AH_GUIASSERT_BIN`, when one is configured (otherwise the agent
    /// resolves `guiassert` on its `PATH`, as this process did).
    pub guiassert_bin: Option<std::path::PathBuf>,
}

/// The agent's environment for Agent Harbor session `ah_id` on GuiAssert
/// session `session` (pure, for testing): `Session.env`, then Agent Harbor's
/// own targeting variables (the session, the substrate, and `state`), and
/// `Session.envUnset` minus anything set (change request C6).
pub(crate) fn agent_desktop_env(
    ah_id: &str,
    session: &Session,
    state: &AgentDesktopState,
) -> AgentDesktopEnv {
    let mut set: Vec<(String, String)> =
        session.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let path = |p: &std::path::Path| p.display().to_string();
    set.push(("AH_DESKTOP_SESSION".to_string(), ah_id.to_string()));
    set.push((
        super::substrate::SUBSTRATE_ENV.to_string(),
        "guiassert".to_string(),
    ));
    if let Some(dir) = &state.registry_dir {
        set.push(("AH_AUTOMATION_SESSIONS_DIR".to_string(), path(dir)));
    }
    set.push((
        "AH_DESKTOP_SESSION_METADATA_DIR".to_string(),
        path(&state.metadata_dir),
    ));
    if let Some(dir) = &state.guiassert_state_dir {
        set.push((
            ah_desktop_guiassert::config::STATE_DIR_ENV.to_string(),
            path(dir),
        ));
    }
    if let Some(bin) = &state.guiassert_bin {
        set.push((ah_desktop_guiassert::config::BIN_ENV.to_string(), path(bin)));
    }
    let unset = session
        .env_unset
        .iter()
        .filter(|name| !set.iter().any(|(k, _)| k == *name))
        .cloned()
        .collect();
    AgentDesktopEnv { set, unset }
}

impl AgentOwnedDesktop {
    /// Start the agent-owned desktop: `session-start --lifetime owner --name
    /// <sessionId>` over this process's own serve daemon (a `local` session
    /// attaches to `host` instead), then register it and write its metadata.
    /// Anything that fails after the start stops the desktop again.
    pub(crate) fn start(session_name: Option<&str>) -> Result<Self> {
        let kind = session_kind(DesktopSessionBackend::from_env())?;
        reap_orphaned_desktops();
        super::session::ensure_unique_name(session_name)?;
        let ga = super::substrate::owner_binding()?;
        let ah_id = super::session::new_session_id();
        let session = match kind {
            Some(kind) => ga.session_start(&SessionStartRequest {
                name: Some(ah_id.clone()),
                lifetime: Lifetime::Owner,
                ..SessionStartRequest::new(kind)
            })?,
            None => ga.session_info(HOST_SESSION)?,
        };
        let started = kind.is_some();
        // From here on dropping `desktop` undoes everything done so far.
        let mut desktop = Self {
            ga,
            ah_id,
            session,
            started,
            registered: false,
            metadata_path: None,
        };
        if started {
            // This process stops the desktop; if it dies first, the record
            // makes the desktop an orphan for the next sweep.
            record_owner(&desktop.ah_id, &desktop.session.id);
        }
        check_started_session(
            &desktop.session,
            if started {
                &desktop.ah_id
            } else {
                HOST_SESSION
            },
        )?;
        if started && desktop.session.lifetime != Lifetime::Owner {
            bail!(
                "GuiAssert started session `{}` with a detached lifetime; an agent-owned \
                 desktop must end with the agent (`--lifetime owner`)",
                desktop.session.id
            );
        }

        let artifacts_dir = super::session::desktop_session_artifacts_dir(&desktop.ah_id);
        std::fs::create_dir_all(&artifacts_dir)
            .with_context(|| format!("create desktop artifacts dir {}", artifacts_dir.display()))?;
        super::session::save_metadata(&session_metadata(
            &desktop.ah_id,
            &desktop.session,
            &artifacts_dir.display().to_string(),
        ))?;
        desktop.metadata_path = Some(super::session::metadata_path(&desktop.ah_id));
        super::session::register_current_process_guiassert_session(
            &desktop.ah_id,
            session_name.map(ToOwned::to_owned),
            &desktop.session.id,
        )?;
        desktop.registered = true;
        Ok(desktop)
    }

    /// The Agent Harbor session id.
    pub(crate) fn session_id(&self) -> &str {
        &self.ah_id
    }

    /// The environment to hand to the agent (see [`agent_desktop_env`]).
    pub(crate) fn agent_env(&self) -> AgentDesktopEnv {
        let config = self.ga.config();
        let state = AgentDesktopState {
            registry_dir: ah_automation_sessions::runtime_dir().ok(),
            metadata_dir: super::session::metadata_dir(),
            guiassert_state_dir: config.state_dir.clone(),
            guiassert_bin: (config.binary
                != std::path::Path::new(ah_desktop_guiassert::config::DEFAULT_BINARY))
            .then(|| config.binary.clone()),
        };
        agent_desktop_env(&self.ah_id, &self.session, &state)
    }
}

impl Drop for AgentOwnedDesktop {
    fn drop(&mut self) {
        if self.registered {
            super::session::unregister_session(&self.ah_id);
        }
        if self.started {
            match stop_desktop_with(&self.ga, &self.session.id) {
                // A desktop known stopped forgets its owner record; one that
                // could not be stopped stays an orphan for the next sweep.
                Ok(()) => forget_session(&self.ah_id, &self.session.id),
                Err(error) => eprintln!(
                    "warning: stopping GuiAssert session {}: {error:#}",
                    self.session.id
                ),
            }
        }
        // Closing the connection also stops any owner session left behind.
        if let Err(error) = self.ga.shutdown(false) {
            eprintln!("warning: shutting down the GuiAssert serve daemon: {error}");
        }
        if let Some(path) = &self.metadata_path {
            let _ = std::fs::remove_file(path);
        }
    }
}

// ---------------------------------------------------------------------------
// session list / info, and stopping
// ---------------------------------------------------------------------------

/// Agent Harbor's reading of a GuiAssert session's state: `running` is
/// `ready` (or `degraded`, when a needed feature is not available), `error`
/// is `dead` (never running), and a stopped or vanished session is
/// `stopped`.
fn ah_state(session: Option<&Session>, degraded: bool) -> &'static str {
    match session.map(|s| s.state) {
        Some(SessionState::Running) if degraded => "degraded",
        Some(SessionState::Running) => "ready",
        Some(SessionState::Starting) => "starting",
        Some(SessionState::Error) => "dead",
        Some(SessionState::Stopping) | Some(SessionState::Stopped) | None => "stopped",
    }
}

/// One session's record: the registry entry as `session list --json` prints
/// it natively, with `state` from GuiAssert and a `guiassert` object holding
/// GuiAssert's `Session` (its displays, `env`, `envUnset`, loopback `vnc`).
pub(crate) fn session_record(
    entity: &Entity,
    session: Option<&Session>,
    degraded: Option<&[String]>,
) -> Value {
    let mut record = super::session::entity_json(entity);
    if let (Some(guiassert_id), Value::Object(map)) = (guiassert_session_of(entity), &mut record) {
        map.insert(
            "state".to_string(),
            Value::String(ah_state(session, degraded.is_some_and(|d| !d.is_empty())).to_string()),
        );
        if let Some(reason) = session.and_then(|s| s.state_reason.clone()) {
            map.insert("stateReason".to_string(), Value::String(reason));
        }
        if let Some(features) = degraded.filter(|d| !d.is_empty()) {
            map.insert("degradedFeatures".to_string(), json!(features));
        }
        map.insert("guiassertSession".to_string(), Value::String(guiassert_id));
        map.insert(
            "guiassert".to_string(),
            session.map_or(Value::Null, |s| {
                serde_json::to_value(s).unwrap_or(Value::Null)
            }),
        );
        if let Some(session) = session {
            map.insert("displayHandle".to_string(), json!(display_handle(session)));
            map.insert(
                "accessibilityHandle".to_string(),
                json!(accessibility_handle(session)),
            );
        }
    }
    record
}

/// `ah desktop session list` on the GuiAssert substrate: every registry
/// entry, each GuiAssert-backed one joined with `session-list`.
pub(crate) async fn run_list(ga: &GuiAssert, entities: &[Entity], json_out: bool) -> Result<()> {
    let lister = ga.clone();
    let sessions = if entities.iter().any(|e| guiassert_session_of(e).is_some()) {
        blocking(move || lister.session_list()).await?
    } else {
        Vec::new()
    };
    let joined: Vec<(&Entity, Option<&Session>)> = entities
        .iter()
        .map(|entity| {
            let session =
                guiassert_session_of(entity).and_then(|id| sessions.iter().find(|s| s.id == id));
            (entity, session)
        })
        .collect();
    if json_out {
        let rows: Vec<Value> = joined.iter().map(|(e, s)| session_record(e, *s, None)).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "sessions": rows }))?
        );
        return Ok(());
    }
    if joined.is_empty() {
        println!("No desktop sessions found.");
        return Ok(());
    }
    println!(
        "{:<18} {:<18} {:<12} {:<10} PID",
        "ID", "NAME", "BACKEND", "STATE"
    );
    for (entity, session) in joined {
        let record = session_record(entity, session, None);
        println!(
            "{:<18} {:<18} {:<12} {:<10} {}",
            entity.id,
            entity.name.as_deref().unwrap_or("-"),
            record["backend"].as_str().unwrap_or("-"),
            record["state"].as_str().unwrap_or("-"),
            entity.pid
        );
    }
    Ok(())
}

/// `ah desktop session info` on the GuiAssert substrate.
pub(crate) async fn run_info(ga: &GuiAssert, entity: &Entity, json_out: bool) -> Result<()> {
    let (session, degraded) = match guiassert_session_of(entity) {
        Some(id) => {
            let bound = ga.with_session(id.clone());
            let reader = ga.clone();
            let session = match blocking(move || reader.session_info(&id)).await {
                Ok(session) => Some(session),
                Err(GuiAssertError::NotFound { .. }) => None,
                Err(error) => return Err(error.into()),
            };
            // A needed feature that is not available makes a running
            // session degraded (spec § "Sessions"). Unprobed: the reading
            // must not start anything in the session.
            let degraded = match &session {
                Some(s) if s.state == SessionState::Running => {
                    let caps = blocking(move || bound.capabilities(false)).await?;
                    Some(degraded_features(&caps.features))
                }
                _ => None,
            };
            (session, degraded)
        }
        None => (None, None),
    };
    let record = session_record(entity, session.as_ref(), degraded.as_deref());
    if json_out {
        println!("{}", serde_json::to_string_pretty(&record)?);
        return Ok(());
    }
    println!("ID:        {}", entity.id);
    println!("Name:      {}", entity.name.as_deref().unwrap_or("-"));
    println!("Backend:   {}", record["backend"].as_str().unwrap_or("-"));
    println!("PID:       {}", entity.pid);
    println!("Idle:      {}s", entity.idle_timeout_seconds);
    println!("State:     {}", record["state"].as_str().unwrap_or("-"));
    if let Some(session) = &session {
        println!("GuiAssert: {} ({})", session.id, session.backend);
        println!("Display:   {}", display_handle(session));
        if let Some(vnc) = &session.vnc {
            println!("VNC:       {}:{}", vnc.host, vnc.port);
        }
    }
    Ok(())
}

/// The needed features GuiAssert reports as `degraded` or `unavailable`.
fn degraded_features(features: &[ah_desktop_guiassert::contract::FeatureReport]) -> Vec<String> {
    use ah_desktop_guiassert::contract::FeatureState;
    NEEDED_FEATURES
        .iter()
        .filter(|needed| {
            features.iter().any(|f| {
                f.feature == **needed
                    && matches!(f.state, FeatureState::Degraded | FeatureState::Unavailable)
            })
        })
        .map(|f| (*f).to_string())
        .collect()
}

/// Stop GuiAssert session `guiassert_id`'s desktop (never `host`), for
/// `session kill` of Agent Harbor session `ah_id`, and forget its owner
/// record.
pub(crate) fn stop_desktop(ah_id: &str, guiassert_id: &str) -> Result<()> {
    if guiassert_id == HOST_SESSION {
        return Ok(());
    }
    let ga = super::substrate::teardown_binding()?;
    stop_desktop_with(&ga, guiassert_id)?;
    forget_session(ah_id, guiassert_id);
    Ok(())
}

/// `session-stop`, reconciled (spec § "Error mapping": a session verb whose
/// outcome is unknown is reconciled with `session-info` before anything
/// else is done): a session that is already gone counts as stopped, an
/// unknown outcome is settled by reading the session, and a stop that fails
/// is retried once with `--force`. `host` is never stopped.
fn stop_desktop_with(ga: &GuiAssert, guiassert_id: &str) -> Result<()> {
    if guiassert_id == HOST_SESSION {
        return Ok(());
    }
    let stopped = |outcome: Result<Session, GuiAssertError>| match outcome {
        Ok(_) | Err(GuiAssertError::NotFound { .. }) => Ok(true),
        Err(GuiAssertError::StateUnknown { .. }) => match ga.session_info(guiassert_id) {
            Err(GuiAssertError::NotFound { .. }) => Ok(true),
            Ok(session) if session.state == SessionState::Stopped => Ok(true),
            Ok(_) => Ok(false),
            Err(error) => Err(error),
        },
        Err(_) => Ok(false),
    };
    if stopped(ga.session_stop(guiassert_id, false))? {
        return Ok(());
    }
    match ga.session_stop(guiassert_id, true) {
        Ok(_) | Err(GuiAssertError::NotFound { .. }) => Ok(()),
        Err(error) => {
            Err(anyhow::Error::new(error)
                .context(format!("stopping GuiAssert session {guiassert_id}")))
        }
    }
}

// ---------------------------------------------------------------------------
// record-start / record-stop
// ---------------------------------------------------------------------------

/// `ah desktop record-start` on the GuiAssert substrate.
pub(crate) async fn run_record_start(
    ga: &GuiAssert,
    args: &super::capture::RecordStartArgs,
) -> Result<()> {
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let output = super::substrate::absolute(super::capture::resolve_output(
        &args.output,
        "recording",
        "mp4",
    ))?;
    let out = output.display().to_string();
    let recording = blocking(move || ga.record_start(&out, &CaptureTarget::PrimaryDisplay)).await?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "status": "recording",
                "recordingId": recording.id,
                "sessionId": session,
                "output": recording.path,
                "startedAt": recording.started_at,
            }))?
        );
    } else {
        println!(
            "Recording {} started in session {session}. Output: {}",
            recording.id, recording.path
        );
        println!("Run `ah desktop record-stop {}` to finish.", recording.id);
    }
    Ok(())
}

/// The recording `record-stop` stops: the named one, which must belong to
/// `session` (a session's recordings are its owner's, spec "Grants"), or the
/// only one in progress in `session`. Pure, for testing.
pub(crate) fn recording_to_stop(
    recordings: &[Recording],
    session: &str,
    named: Option<&str>,
) -> Result<String> {
    let in_session = |r: &&Recording| r.source.session.as_deref() == Some(session);
    if let Some(id) = named {
        return match recordings.iter().find(|r| r.id == id) {
            Some(r) if !in_session(&r) => bail!(
                "recording {id} belongs to session {}, not {session}",
                r.source.session.as_deref().unwrap_or("-")
            ),
            // Unlisted ids go to GuiAssert, whose not-found is the answer.
            _ => Ok(id.to_string()),
        };
    }
    let active: Vec<&Recording> = recordings
        .iter()
        .filter(in_session)
        .filter(|r| r.state == RecordingState::Recording)
        .collect();
    match active.as_slice() {
        [] => bail!("no recording in progress in desktop session {session}"),
        [only] => Ok(only.id.clone()),
        many => bail!(
            "{} recordings are in progress in desktop session {session} ({}); name the one to \
             stop",
            many.len(),
            many.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// `ah desktop record-stop` on the GuiAssert substrate: the capture manifest
/// of the finalized recording, with GuiAssert's measured duration.
pub(crate) async fn run_record_stop(
    ga: &GuiAssert,
    args: &super::capture::RecordStopArgs,
) -> Result<()> {
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let named = args.recording_id.clone();
    let lister = ga.clone();
    let listed = session.clone();
    let id = blocking(move || Ok(lister.recordings())).await?;
    let id = match id {
        Ok(recordings) => recording_to_stop(&recordings, &listed, named.as_deref())?,
        // Without a listing only a named recording can be stopped.
        Err(error) => match named {
            Some(named) => named,
            None => return Err(error.into()),
        },
    };
    let recording = blocking(move || ga.record_stop(&id)).await?;
    super::substrate::print_recording_manifest(&session, &recording, args.json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_desktop_guiassert::contract::{ImageSource, ImageSourceKind};

    fn recording(id: &str, session: &str, state: RecordingState) -> Recording {
        Recording {
            id: id.to_string(),
            path: format!("/tmp/{id}.mp4"),
            state,
            format: "mp4".to_string(),
            width: 1280,
            height: 800,
            fps: 30.0,
            duration_ms: None,
            frames: None,
            source: ImageSource {
                kind: ImageSourceKind::Display,
                id: Some("display-1".to_string()),
                session: Some(session.to_string()),
            },
            started_at: "2026-10-24T00:00:00Z".to_string(),
            stopped_at: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn record_stop_takes_the_sessions_only_recording_in_progress() {
        let recordings = vec![
            recording("rec-a", "d-one", RecordingState::Stopped),
            recording("rec-b", "d-one", RecordingState::Recording),
            recording("rec-c", "d-two", RecordingState::Recording),
        ];
        assert_eq!(
            recording_to_stop(&recordings, "d-one", None).unwrap(),
            "rec-b"
        );
        assert_eq!(
            recording_to_stop(&recordings, "d-two", None).unwrap(),
            "rec-c"
        );
        let none = recording_to_stop(&recordings, "d-three", None).unwrap_err();
        assert!(
            none.to_string().contains("no recording in progress"),
            "{none}"
        );
        // Negative controls: two at once must be named, and another
        // session's recording is not this session's to stop.
        let mut two = recordings.clone();
        two.push(recording("rec-d", "d-one", RecordingState::Recording));
        let many = recording_to_stop(&two, "d-one", None).unwrap_err();
        assert!(many.to_string().contains("rec-b, rec-d"), "{many}");
        assert_eq!(
            recording_to_stop(&two, "d-one", Some("rec-d")).unwrap(),
            "rec-d"
        );
        let foreign = recording_to_stop(&two, "d-one", Some("rec-c")).unwrap_err();
        assert!(
            foreign.to_string().contains("belongs to session d-two"),
            "{foreign}"
        );
        assert_eq!(
            recording_to_stop(&two, "d-one", Some("rec-zz")).unwrap(),
            "rec-zz"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_records_of_dead_owners_are_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let me = super::super::session::self_process_ref().unwrap();
        let write = |file: &str, ah: &str, ga: &str, pid: u32, start: u64| {
            std::fs::write(
                dir.path().join(file),
                json!({"agentHarborSession": ah, "guiassertSession": ga,
                       "pid": pid, "pidStartTime": start})
                .to_string(),
            )
            .unwrap();
        };
        // Alive: this test process.
        write(
            "owner-d-alive.json",
            "d-alive",
            "d-alive",
            me.pid,
            me.start_time,
        );
        // Dead: this pid with another start time is not this process.
        write(
            "owner-d-dead.json",
            "d-dead",
            "d-dead",
            me.pid,
            me.start_time + 1,
        );
        // Never `host`, never a record whose file name is not its own, and
        // never anything that is not a record.
        write(
            "owner-d-host.json",
            "d-host",
            HOST_SESSION,
            me.pid,
            me.start_time + 1,
        );
        write(
            "owner-d-other.json",
            "d-elsewhere",
            "d-elsewhere",
            me.pid,
            me.start_time + 1,
        );
        std::fs::write(dir.path().join("owner-d-junk.json"), "not json").unwrap();
        std::fs::write(dir.path().join("pointer-d-dead.json"), "{}").unwrap();
        assert_eq!(
            orphaned_records(dir.path()),
            vec![("d-dead".to_string(), "d-dead".to_string())]
        );
        assert!(plain_file_stem("d-0123456789ab"));
        for bad in ["", "../x", ".hidden", "a/b", "x\0"] {
            assert!(!plain_file_stem(bad), "{bad:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_loopback_vnc_endpoints_are_accepted() {
        for host in [
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "[::1]",
            "localhost",
            "LocalHost",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in ["0.0.0.0", "::", "192.0.2.10", "example.invalid", ""] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_display_handle_is_an_absolute_wayland_socket_or_the_x_display() {
        let mut session: Session = serde_json::from_value(json!({
            "id": "d-0123456789ab", "name": "d-0123456789ab", "kind": "headless",
            "backend": "linux-sway", "platform": "linux", "state": "running",
            "stateReason": null, "lifetime": "detached",
            "isolation": {"pixels": true, "input": true, "clipboard": true},
            "displays": [], "env": {"WAYLAND_DISPLAY": "wayland-1",
              "XDG_RUNTIME_DIR": "/run/user/1000/ga-x", "AT_SPI_BUS_ADDRESS": "unix:path=/a"},
            "envUnset": ["DISPLAY"], "vnc": null,
            "backends": {"capture": "linux-wlr", "tree": "linux-atspi", "input": "linux-wlr-virtual"},
            "createdAt": "2026-10-24T00:00:00Z", "hostPid": 42
        }))
        .unwrap();
        assert_eq!(display_handle(&session), "/run/user/1000/ga-x/wayland-1");
        assert_eq!(accessibility_handle(&session), "unix:path=/a");
        session.env.clear();
        session.env.insert("DISPLAY".to_string(), ":7".to_string());
        assert_eq!(display_handle(&session), ":7");
        assert_eq!(accessibility_handle(&session), "guiassert:d-0123456789ab");
        session.env.clear();
        assert_eq!(display_handle(&session), super::super::session::NO_DISPLAY);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_error_session_is_dead_and_never_running() {
        let base: Session = serde_json::from_value(json!({
            "id": "d-1", "name": "d-1", "kind": "headless", "backend": "fixture",
            "platform": "fixture", "state": "error", "stateReason": "host-died",
            "lifetime": "detached",
            "isolation": {"pixels": true, "input": true, "clipboard": true},
            "displays": [], "env": {}, "envUnset": [], "vnc": null,
            "backends": {"capture": "fixture", "tree": "fixture", "input": "fixture"},
            "createdAt": "2026-10-24T00:00:00Z", "hostPid": null
        }))
        .unwrap();
        assert_eq!(ah_state(Some(&base), false), "dead");
        let running = Session {
            state: SessionState::Running,
            ..base.clone()
        };
        assert_eq!(ah_state(Some(&running), false), "ready");
        assert_eq!(ah_state(Some(&running), true), "degraded");
        assert_eq!(ah_state(None, false), "stopped");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_agent_gets_session_env_minus_env_unset_and_agent_harbors_targeting() {
        let session: Session = serde_json::from_value(json!({
            "id": "d-agentowned01", "name": "d-agentowned01", "kind": "headless",
            "backend": "linux-sway", "platform": "linux", "state": "running",
            "stateReason": null, "lifetime": "owner",
            "isolation": {"pixels": true, "input": true, "clipboard": true},
            "displays": [], "env": {"WAYLAND_DISPLAY": "wayland-1",
              "XDG_RUNTIME_DIR": "/run/user/1000/ga-y",
              "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/ga-y/bus"},
            // `XDG_RUNTIME_DIR` is set by the session, so it is never also
            // removed, whatever envUnset says.
            "envUnset": ["DISPLAY", "NO_AT_BRIDGE", "XDG_RUNTIME_DIR"], "vnc": null,
            "backends": {"capture": "linux-wlr", "tree": "linux-atspi", "input": "linux-wlr-virtual"},
            "createdAt": "2026-10-24T00:00:00Z", "hostPid": 42
        }))
        .unwrap();
        let state = AgentDesktopState {
            registry_dir: Some("/run/user/1000/agent-harbor".into()),
            metadata_dir: "/tmp/ah-desktop-session-metadata".into(),
            guiassert_state_dir: Some("/tmp/ah-desktop-session-metadata/guiassert".into()),
            guiassert_bin: None,
        };
        let env = agent_desktop_env("d-agentowned01", &session, &state);
        let get = |k: &str| env.set.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("WAYLAND_DISPLAY"), Some("wayland-1"));
        assert_eq!(get("XDG_RUNTIME_DIR"), Some("/run/user/1000/ga-y"));
        assert_eq!(
            get("DBUS_SESSION_BUS_ADDRESS"),
            Some("unix:path=/run/user/1000/ga-y/bus")
        );
        assert_eq!(get("AH_DESKTOP_SESSION"), Some("d-agentowned01"));
        assert_eq!(get("AH_DESKTOP_SUBSTRATE"), Some("guiassert"));
        // Pinned, because the session's XDG_RUNTIME_DIR would move the
        // default registry directory.
        assert_eq!(
            get("AH_AUTOMATION_SESSIONS_DIR"),
            Some("/run/user/1000/agent-harbor")
        );
        assert_eq!(
            get("AH_GUIASSERT_STATE_DIR"),
            Some("/tmp/ah-desktop-session-metadata/guiassert")
        );
        assert_eq!(get("AH_GUIASSERT_BIN"), None, "the PATH lookup is kept");
        assert_eq!(
            env.unset,
            vec!["DISPLAY".to_string(), "NO_AT_BRIDGE".to_string()]
        );
        let with_bin = agent_desktop_env(
            "d-agentowned01",
            &session,
            &AgentDesktopState {
                guiassert_bin: Some("/opt/guiassert/bin/guiassert".into()),
                ..state
            },
        );
        assert!(with_bin.set.contains(&(
            "AH_GUIASSERT_BIN".to_string(),
            "/opt/guiassert/bin/guiassert".to_string()
        )));
    }
}
