// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop session remote-view {start,stop,status}` — the **session-scoped**
//! remote-view surface.
//!
//! # Why this shape, and why not the old one
//!
//! An earlier `ah desktop remote-view-start/-stop/-status` existed and was
//! deliberately deleted by commit `d8f2a5e82` under
//! `specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current Bugs"
//! #2/#3: it was a *globally reachable ad-hoc* remote-view session backed by a
//! single global state file, so two callers raced over one surface and any
//! caller could stop a surface without naming whose it was.
//! `crates/ah-cli/tests/login_request_m6.rs::verify_no_global_remote_view_state_remains`
//! is the standing guard against that shape returning.
//!
//! This surface does not reintroduce it. It is the *session-scoped* analogue of
//! the request-id-keyed login surface:
//!
//! | | login surface | this surface |
//! |---|---|---|
//! | key | `LoginRequest.id` | `DesktopSession.sessionId` (M1.a1) |
//! | registry | `login-surface-<request_id>.json` | `remote-view-<session_id>.json` |
//! | lifetime | the request (terminal transition tears down) | the session (`stop`, or any session teardown — see below) |
//! | reachability | `/novnc/{request_id}/…`, owner-checked | `--session <id>`, resolved against the desktop session registry |
//!
//! Every verb names its session. There is no ambient "the" remote-view session
//! to start, inspect or stop, no global state file, and no clock-based expiry.
//! Two concurrent desktop sessions own two independent surfaces, and a stop on
//! one signals only that one's host PIDs — asserted in this module's tests.
//!
//! That is a property of *this* layer — the registry keying, the per-session
//! host identity, the scoped `stop` — and it holds for whatever host the
//! provider launches. It is not a claim that any given provider's host program
//! tolerates a second concurrent instance: upstream RustDesk does not, because
//! its IPC socket path is process-wide. **Measured on a Linux guest on
//! 2026-09-21** (see [`rustdesk_provider`](super::rustdesk_provider), finding
//! 6), that is worse than "the second one fails": the second host tells the
//! incumbent to close *before* exiting `255` itself, so both die and neither
//! session keeps a remote view. [`start_surface`] therefore refuses to start a
//! RustDesk host while another session already has a live one — declining is
//! strictly better than destroying the other session's surface and then
//! failing anyway. That ceiling is upstream's; this module only stops the CLI
//! from walking into it.
//!
//! # Lifetime
//!
//! The host is spawned detached (`setsid`) so it outlives the `ah` process that
//! started it, and its PIDs are persisted into the session's registry entry.
//! `stop` is therefore able to terminate a host it did not spawn, which is the
//! cross-process case the whole registry exists for.
//!
//! The surface's lifetime is bounded by its session, never by a timer. Being
//! detached, the host is in its own process group and no ambient sweep reaches
//! it, so *every* path that ends a desktop session calls
//! [`session::teardown_session_remote_view`](super::session::teardown_session_remote_view)
//! explicitly:
//!
//! - `ah desktop session remote-view stop --session <id>` — the explicit verb;
//! - `ah desktop session kill` — `session::kill_one`, before it signals the
//!   session host;
//! - the lifecycle host's own exit — SIGTERM, the idle reaper, and an
//!   externally removed registry entry all fall through the same cleanup;
//! - `DesktopSessionLifecycle::drop` (Linux), via `session::unregister_session`.
//!
//! Those cover every *orderly* end of a session. A session host that is
//! `SIGKILL`ed runs none of them, so [`reap_orphaned_surfaces`] is the
//! backstop: it tears down any surface whose owning session the desktop
//! registry no longer knows, and it runs on `ah desktop session list` and
//! `ah desktop session kill`. The one thing a surface never outlives is its
//! session.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print user-facing output.

use ah_automation_sessions::{EntityKind, Registry};
use ah_domain_types::remote_view::{
    RemoteViewConfig, RemoteViewOperations, RemoteViewProvider, RemoteViewStatus,
};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};

use super::remote_view_registry::{self, SessionSurfaceEntry};
use super::rustdesk_host_claim;

/// The remote-view provider selected on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SurfaceProvider {
    /// Upstream RustDesk — the baseline cross-platform intervention path.
    Rustdesk,
    /// wayvnc — the Linux-only wlroots/VNC diagnostic fallback.
    Wayvnc,
}

impl From<SurfaceProvider> for RemoteViewProvider {
    fn from(value: SurfaceProvider) -> Self {
        match value {
            SurfaceProvider::Rustdesk => RemoteViewProvider::Rustdesk,
            SurfaceProvider::Wayvnc => RemoteViewProvider::Wayvnc,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct RemoteViewArgs {
    #[command(subcommand)]
    pub command: RemoteViewCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum RemoteViewCommands {
    /// Start a remote-view host for one desktop session
    Start(SurfaceStartArgs),
    /// Stop the remote-view host owned by one desktop session
    Stop(SurfaceStopArgs),
    /// Report the remote-view surface owned by one desktop session
    Status(SurfaceStatusArgs),
}

impl RemoteViewArgs {
    pub fn run(self) -> Result<()> {
        match self.command {
            RemoteViewCommands::Start(args) => args.run(),
            RemoteViewCommands::Stop(args) => args.run(),
            RemoteViewCommands::Status(args) => args.run(),
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct SurfaceStartArgs {
    /// Desktop session id or name that will own the surface. Defaults to
    /// `AH_DESKTOP_SESSION`.
    #[arg(long)]
    pub session: Option<String>,

    /// Remote-view provider to launch
    #[arg(long, value_enum, default_value = "rustdesk")]
    pub provider: SurfaceProvider,

    /// Self-hosted relay/signalling endpoint (RustDesk hbbs/hbbr), or the
    /// `host:port` wayvnc binds to
    #[arg(long)]
    pub server_endpoint: String,

    /// Access password/token for the host. Defaults to none.
    #[arg(long)]
    pub access_token: Option<String>,

    /// Browser client URL to record on the surface entry
    #[arg(long)]
    pub web_client_url: Option<String>,

    /// Emit JSON instead of a human-readable line
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SurfaceStopArgs {
    /// Desktop session id or name whose surface is stopped. Defaults to
    /// `AH_DESKTOP_SESSION`.
    #[arg(long)]
    pub session: Option<String>,

    /// Emit JSON instead of a human-readable line
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SurfaceStatusArgs {
    /// Desktop session id or name to report. Defaults to `AH_DESKTOP_SESSION`.
    #[arg(long)]
    pub session: Option<String>,

    /// Emit JSON instead of a human-readable line
    #[arg(long)]
    pub json: bool,
}

impl SurfaceStartArgs {
    pub fn run(self) -> Result<()> {
        let session_id = resolve_session_key(self.session.as_deref())?;
        let config = RemoteViewConfig {
            provider: self.provider.into(),
            server_endpoint: self.server_endpoint,
            host_id: host_id_for_session(&session_id),
            access_token: self.access_token,
            web_client_url: self.web_client_url,
        };
        let entry = start_surface(&session_id, &config)?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&start_payload(&entry)?)?);
        } else {
            println!(
                "Remote view started for desktop session {} ({:?}); host PIDs {:?}",
                entry.session_id, entry.provider, entry.pids
            );
        }
        Ok(())
    }
}

impl SurfaceStopArgs {
    pub fn run(self) -> Result<()> {
        let session_id = resolve_session_key(self.session.as_deref())?;
        let payload = stop_payload(&session_id)?;
        let stopped = payload["stopped"] == serde_json::Value::Bool(true);
        if self.json {
            println!("{payload}");
        } else if stopped {
            println!("Remote view stopped for desktop session {session_id}");
        } else {
            println!("No remote view is registered for desktop session {session_id}");
        }
        Ok(())
    }
}

impl SurfaceStatusArgs {
    pub fn run(self) -> Result<()> {
        let session_id = resolve_session_key(self.session.as_deref())?;
        let entry = surface_state(&session_id)?;
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&status_payload(&session_id, entry.as_ref()))?
            );
        } else {
            match &entry {
                Some(entry) => println!(
                    "Desktop session {}: {:?} remote view, state {:?}, host PIDs {:?}, live {}",
                    entry.session_id,
                    entry.provider,
                    entry.status.state,
                    entry.pids,
                    entry.is_live()
                ),
                None => println!("Desktop session {session_id}: no remote view"),
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Core — the session-scoped surface lifecycle, independent of clap.
// ---------------------------------------------------------------------------

/// The RustDesk/wayvnc host identity derived from a desktop session id. The
/// providers use it to give each session its own state (RustDesk's config
/// directory, wayvnc's control socket), so two sessions never collide *in the
/// state this layer hands out*. RustDesk additionally owns a process-wide IPC
/// socket that no session key reaches — see
/// [`rustdesk_provider`](super::rustdesk_provider).
pub(crate) fn host_id_for_session(session_id: &str) -> String {
    format!("ah-desktop-{session_id}")
}

/// Resolve which desktop session a verb is scoped to.
///
/// `--session` wins, then `AH_DESKTOP_SESSION`. The value is resolved through
/// the desktop session registry so a *name* becomes the canonical
/// `sessionId` — the registry key must be the session id, never a nickname
/// that could alias two different surfaces. Refuses to fall back to "the"
/// session: an unnamed surface is exactly what the global shape was.
pub(crate) fn resolve_session_key(explicit: Option<&str>) -> Result<String> {
    let env_var = EntityKind::Desktop.env_var();
    let requested = match explicit.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => value.to_string(),
        None => match std::env::var(env_var).ok().map(|v| v.trim().to_string()) {
            Some(value) if !value.is_empty() => value,
            _ => bail!(
                "no desktop session named: pass --session <id> or set {env_var}. \
                 The remote-view surface is scoped to a session and is never global."
            ),
        },
    };

    let registry = Registry::open(EntityKind::Desktop)
        .context("failed to open the desktop session registry")?;
    match registry
        .get(&requested)
        .context("failed to read the desktop session registry")?
    {
        Some(entity) => Ok(entity.id),
        None => bail!("desktop session not found: {requested}"),
    }
}

/// Start a remote-view host owned by `session_id` and register its surface.
pub(crate) fn start_surface(
    session_id: &str,
    config: &RemoteViewConfig,
) -> Result<SessionSurfaceEntry> {
    if let Some(existing) = remote_view_registry::load(session_id)? {
        if existing.is_live() {
            bail!(
                "desktop session {session_id} already has a live remote view (host PIDs {:?}); \
                 stop it first",
                existing.pids
            );
        }
        // A stale entry from a host that died: clear it rather than refusing
        // forever. Only this session's entry is touched.
        remote_view_registry::teardown(session_id)?;
    }

    // The machine-wide claim comes *first*, and before anything is spawned.
    //
    // The check below used to be the whole guard, and a check is not a claim:
    // the registry entry that would make a second caller refuse is not written
    // until the host has been spawned and has survived its settle window,
    // hundreds of milliseconds later. Two `ah` processes that both looked in
    // that window both passed it, both spawned, and upstream's destructive
    // path — the second host closing the first — ran anyway. Claiming the
    // machine atomically before the spawn is what makes that unreachable
    // rather than merely unlikely. See
    // [`rustdesk_host_claim`](super::rustdesk_host_claim).
    //
    // Only RustDesk claims: `wayvnc` has no singleton IPC socket, and two
    // wayvnc surfaces share nothing.
    let claim = match config.provider {
        RemoteViewProvider::Rustdesk => Some(rustdesk_host_claim::acquire(session_id)?),
        _ => None,
    };

    // Still asked, because the claim only covers surfaces this code path
    // started: an entry written by an older build, or one restored by hand,
    // holds no claim but may hold a live host.
    match rustdesk_conflict_elsewhere(session_id, &config.provider) {
        Some(RustdeskConflict::LiveSurface(other)) => bail!(
            "desktop session {other} already has a live RustDesk remote view, and upstream \
             RustDesk allows only one host per machine: its IPC socket path is process-wide. \
             Measured on Linux at RustDesk 1.4.6 — a second host does not merely fail, it sends \
             the running one a close message and *both* exit, so starting this one would destroy \
             session {other}'s remote view too. Stop that session's remote view first."
        ),
        Some(RustdeskConflict::UnreadableEntry { session_id, path }) => bail!(
            "the remote-view surface entry for desktop session {session_id} at {} cannot be \
             read, so there is no way to tell whether that session's RustDesk host is live. \
             Refusing to start a second RustDesk host: upstream allows only one per machine, and \
             a second one closes the first rather than merely failing. Stop that session's \
             remote view, or remove that file once no `rustdesk --server` is running.",
            path.display()
        ),
        None => {}
    }

    let mut provider = build_provider(config.provider.clone(), session_id);
    let status: RemoteViewStatus = provider
        .start(config)
        .map_err(|error| anyhow::anyhow!("failed to start the remote-view host: {error}"))?;
    let pids = provider.pids();
    if pids.is_empty() {
        // The provider reported success without any host process. Nothing a
        // viewer could connect to, and nothing a later `stop` could terminate.
        let _ = provider.stop();
        bail!("the remote-view provider reported no host process; refusing to register a surface");
    }
    // Asked only after the host survived its settle window, because for RustDesk
    // this reads the config root the host has by then rewritten with the id it
    // registered under.
    let dialable_id = provider.dialable_id();

    let entry = SessionSurfaceEntry {
        session_id: session_id.to_string(),
        provider: config.provider.clone(),
        config: config.clone(),
        status,
        pids,
        dialable_id,
    };
    remote_view_registry::register(&entry)?;

    // The entry is on disk, so the registry — not this process — now vouches
    // for the claim. Everything before this point releases it on any early
    // return, through `ClaimGuard::drop`.
    if let Some(claim) = claim {
        claim.keep();
    }

    // The provider handle is dropped here, and that is deliberately harmless:
    // the providers hold their hosts as `ah_proc_contain::ReapOnDrop`, whose
    // drop neither kills nor waits, so the detached host keeps running and the
    // registry entry written above becomes the only thing that can end it. The
    // drop hands each host to a reaper thread, so a host that a later `stop`
    // (which only signals the recorded pids) or a crash ends is reaped rather
    // than left a zombie of this process — the desktop MCP server serves start
    // and stop in one long-lived process. From here on the reaper owns those
    // pids: nothing in this process may wait for them
    // (`specs/Auto-Daemonization.md` § "Reaping what a long-lived process
    // spawns").
    drop(provider);
    Ok(entry)
}

/// Stop the remote-view host owned by `session_id`. Returns whether a surface
/// was registered. Signals only this session's PIDs.
pub(crate) fn stop_surface(session_id: &str) -> Result<bool> {
    remote_view_registry::teardown(session_id)
}

/// The surface registered for `session_id`, if any.
pub(crate) fn surface_state(session_id: &str) -> Result<Option<SessionSurfaceEntry>> {
    remote_view_registry::load(session_id)
}

// ---------------------------------------------------------------------------
// The machine-readable payloads — one definition, two public surfaces
// ---------------------------------------------------------------------------
//
// M2.e's deliverable names "the public CLI **and MCP** surfaces", and the only
// honest way to make "they produce the same result" true is for them to be the
// same code rather than two implementations that agree today. The three verbs'
// `--json` output is therefore defined *here*, once; `SurfaceStartArgs::run`
// and friends print what these return, and `super::mcp_exec` answers
// `tools/call` with exactly the same values. That is the same property M3.c
// established for the listings — see `mcp_exec`'s module docs — pushed down to
// the payload as well as to the lifecycle call.
//
// Note what this does *not* make structural: nothing in the type system forces
// `mcp_exec` to call these. A second implementation there would compile. What
// holds the parity shut is `mcp_exec`'s
// `remote_view_payloads_are_the_cli_verbs_own` test, which compares the two
// call sites' values — and that is exactly why it exists.

/// The `start` verb's payload: the registered surface entry, without its
/// access token.
pub(crate) fn start_payload(entry: &SessionSurfaceEntry) -> Result<serde_json::Value> {
    Ok(shown(serde_json::to_value(entry)?))
}

/// A surface entry as a payload shows it: without `config.accessToken` (SEC-514).
/// The token is the credential a viewer connects with. Whoever started the
/// surface supplied it and has it already; a `start` or `status` answer — to an
/// MCP client in particular — must not hand it to whoever asks.
fn shown(mut entry: serde_json::Value) -> serde_json::Value {
    if let Some(config) = entry.get_mut("config").and_then(|c| c.as_object_mut()) {
        config.remove("accessToken");
    }
    entry
}

/// Refuse a bind endpoint that is not on loopback (SEC-514).
///
/// wayvnc and the noVNC web client listen where their endpoints say, so an
/// endpoint of `0.0.0.0:5900` or a routable address publishes the desktop on
/// the network. A verb started by an agent may bind loopback or a Unix-domain
/// socket (`unix:<path>`) only; the operator's CLI is not limited.
pub(crate) fn require_loopback_bind(endpoint: &str) -> Result<()> {
    if endpoint.strip_prefix("unix:").is_some_and(|path| !path.is_empty()) {
        return Ok(());
    }
    let host = endpoint
        .rsplit_once(':')
        .map(|(host, _)| host)
        .unwrap_or(endpoint)
        .trim_start_matches('[')
        .trim_end_matches(']');
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if !loopback {
        bail!(
            "refusing to bind the remote view on {endpoint}: an agent's remote view binds \
             to loopback only (127.0.0.1 or ::1)"
        );
    }
    Ok(())
}

/// The `stop` verb's payload. Tears the surface down as a side effect, exactly
/// as the verb does — there is no read-only spelling of `stop`.
pub(crate) fn stop_payload(session_id: &str) -> Result<serde_json::Value> {
    let stopped = stop_surface(session_id)?;
    Ok(serde_json::json!({ "sessionId": session_id, "stopped": stopped }))
}

/// The `status` verb's payload: the entry, or the explicit "this session has no
/// surface" shape. A session without a surface is reported rather than being an
/// error, because "is anything running for me?" is the question `status`
/// answers.
pub(crate) fn status_payload(
    session_id: &str,
    entry: Option<&SessionSurfaceEntry>,
) -> serde_json::Value {
    match entry {
        Some(entry) => serde_json::to_value(entry).map(shown).unwrap_or_else(
            // `SessionSurfaceEntry` is a plain struct of strings, enums and
            // integers, so this is unreachable; reporting the session's state
            // as unknown is still better than panicking inside a status verb.
            |error| serde_json::json!({ "sessionId": session_id, "error": error.to_string() }),
        ),
        None => serde_json::json!({ "sessionId": session_id, "state": "disconnected" }),
    }
}

/// Tear down every registered surface whose owning desktop session is gone,
/// returning how many were reaped.
///
/// This is the backstop for the one case the wired teardown paths (see this
/// module's "Lifetime" section) cannot cover: a session host that is
/// `SIGKILL`ed, or a machine that loses power, runs no cleanup at all, and the
/// remote-view host is `setsid()`-detached precisely so that it survives its
/// spawner. Without this sweep that host would keep serving with nothing able
/// to reach it — `stop` resolves `--session` through the desktop registry,
/// which no longer has the id.
///
/// The orphan condition is exact rather than heuristic: the desktop registry
/// garbage-collects an entity whose recorded `(pid, pid_start_time)` no longer
/// resolves, so "the registry has no such id" means the session is over. A
/// registry that cannot be read is never treated as an orphan — on doubt,
/// nothing is killed.
///
/// This sweep therefore reads the surface registry through
/// [`remote_view_registry::list`], which **skips** entries it cannot parse.
/// That is the safe direction *here*, and only here: this function terminates
/// processes, so an entry whose contents are unintelligible must not be acted
/// on. The start guard needs the opposite answer from the same directory and
/// gets it from [`remote_view_registry::scan`] — see
/// [`rustdesk_conflict_elsewhere`].
///
/// Releasing the machine-wide RustDesk claim is not a separate step: reaping
/// goes through [`remote_view_registry::teardown`], which releases a claim
/// naming the session it is tearing down.
pub(crate) fn reap_orphaned_surfaces() -> Result<usize> {
    let registry = Registry::open(EntityKind::Desktop)
        .context("failed to open the desktop session registry")?;
    let mut reaped = 0usize;
    for entry in remote_view_registry::list() {
        match registry.get(&entry.session_id) {
            // Still owned by a live session, or the registry could not be read
            // — either way, leave it alone.
            Ok(Some(_)) | Err(_) => continue,
            Ok(None) => {}
        }
        if remote_view_registry::teardown(&entry.session_id)? {
            reaped += 1;
        }
    }
    Ok(reaped)
}

/// A reason another session's registry entry forbids starting a RustDesk host
/// here.
enum RustdeskConflict {
    /// That session's RustDesk host is demonstrably alive.
    LiveSurface(String),
    /// That session's entry cannot be read, so its host cannot be probed.
    UnreadableEntry {
        session_id: String,
        path: std::path::PathBuf,
    },
}

/// Whether some *other* session's registry entry forbids starting a RustDesk
/// host, when the surface about to start is a RustDesk one.
///
/// Upstream RustDesk's IPC socket is process-wide, and a second host does not
/// just fail — it closes the first (measured; see
/// [`rustdesk_provider`](super::rustdesk_provider), finding 6). Only RustDesk
/// surfaces are considered on both sides: `wayvnc` has no such singleton, and
/// a RustDesk host and a wayvnc host share nothing.
///
/// # Why this one fails *closed*
///
/// [`remote_view_registry::list`] drops entries it cannot parse, and for
/// [`reap_orphaned_surfaces`] that is the safe direction: the reaper kills
/// processes, so an entry it cannot understand must not be acted on. Here the
/// safe direction is the opposite one. An unparseable entry may belong to a
/// live RustDesk session, and skipping it would let this start proceed and
/// destroy that session's remote view — the exact outcome the guard exists to
/// prevent. Refusing instead costs an error message and names the file to fix.
/// The two callers therefore read the registry through two different
/// functions, [`remote_view_registry::scan`] and [`remote_view_registry::list`].
///
/// An unreadable entry for *this* session is not a conflict: the session id is
/// legible in the file name whatever the contents are, and a session cannot
/// block itself.
///
/// An unreadable entry could in principle be a `wayvnc` surface, which shares
/// nothing with RustDesk and would not need to block anything. That cannot be
/// told apart from a RustDesk one without parsing the file, and guessing in
/// the permissive direction is what this function exists not to do.
fn rustdesk_conflict_elsewhere(
    session_id: &str,
    provider: &RemoteViewProvider,
) -> Option<RustdeskConflict> {
    if *provider != RemoteViewProvider::Rustdesk {
        return None;
    }
    let scan = remote_view_registry::scan();
    if let Some(entry) = scan.entries.iter().find(|entry| {
        entry.session_id != session_id
            && entry.provider == RemoteViewProvider::Rustdesk
            && entry.is_live()
    }) {
        return Some(RustdeskConflict::LiveSurface(entry.session_id.clone()));
    }
    scan.unreadable
        .into_iter()
        .find(|entry| entry.session_id != session_id)
        .map(|entry| RustdeskConflict::UnreadableEntry {
            session_id: entry.session_id,
            path: entry.path,
        })
}

/// The operations this layer needs from a remote-view provider: the
/// provider-neutral contract, plus the address a viewer dials.
///
/// The extra method lives here rather than on
/// [`RemoteViewOperations`](ah_domain_types::remote_view::RemoteViewOperations)
/// for the same reason [`SessionSurfaceEntry`] does — see
/// [`remote_view_registry`](super::remote_view_registry)'s module docs: the
/// cross-crate vocabulary is session-agnostic and shared, and nothing about
/// *this* composition required changing it. `ah-domain-types` stays at a zero
/// diff.
///
/// The default is `None`, which is the honest answer for a provider that does
/// not have one address to give. It is not "not implemented yet": a `wayvnc`
/// surface is reached at the compositor's VNC endpoint, which this layer does
/// not learn from the provider today.
pub(crate) trait SessionProvider: RemoteViewOperations {
    fn dialable_id(&self) -> Option<String> {
        None
    }
}

impl SessionProvider for super::rustdesk_provider::RustdeskProvider {
    fn dialable_id(&self) -> Option<String> {
        super::rustdesk_provider::RustdeskProvider::dialable_id(self)
    }
}

impl SessionProvider for super::wayvnc_provider::WayvncProvider {}

/// The display the named session runs on, as its own metadata records it, or
/// `None` when there is no metadata, no display in it, or it cannot be read.
///
/// The session's *persisted* handle is the only honest source here. The `ah`
/// process serving this verb is an operator's shell — usually over ssh — and
/// its own `DISPLAY`/`WAYLAND_DISPLAY` name the operator's desktop, not the
/// session's: the session's compositor lives in the detached
/// `internal-session-host` process (`session.rs:696`), which writes the handle
/// to metadata (`session.rs:809`) precisely so other processes can find it.
/// That is how every other cross-process consumer of this session's display
/// already works (`convenience.rs:626`, `actions.rs:1098`, `capture.rs:247`),
/// and they share this one's reading of the handle too — see
/// [`SessionDisplay::from_session_handle`](super::session::SessionDisplay::from_session_handle).
///
/// A missing or unreadable metadata file is *not* an error. This value only
/// makes a remote view work better when it is known; a surface that could be
/// started before must not stop starting because a metadata file went missing.
///
/// This lookup and its use in [`build_provider`] are the *wiring* half of the
/// display declaration, and they are covered as such: deleting the
/// `with_session_display` call below left the whole `use_cmd::desktop` suite
/// green until `tests::the_started_host_is_told_this_sessions_display_and_no_one_elses`
/// was written, because every existing test stopped at the provider's own API.
fn session_display_handle(session_id: &str) -> Option<String> {
    super::session::load_metadata(session_id)
        .ok()
        .flatten()
        .map(|session| session.display_handle)
}

fn build_provider(provider: RemoteViewProvider, session_id: &str) -> Box<dyn SessionProvider> {
    match provider {
        RemoteViewProvider::Rustdesk => {
            let mut rustdesk = super::rustdesk_provider::RustdeskProvider::new();
            if let Some(handle) = session_display_handle(session_id) {
                rustdesk = rustdesk.with_session_display(&handle);
            }
            Box::new(rustdesk)
        }
        RemoteViewProvider::Wayvnc => Box::new(super::wayvnc_provider::WayvncProvider::new()),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn the_host_identity_is_derived_from_the_session_id() {
        assert_eq!(host_id_for_session("d-abc"), "ah-desktop-d-abc");
        assert_ne!(host_id_for_session("d-a"), host_id_for_session("d-b"));
    }

    /// Plant a desktop session's persisted metadata with a given
    /// `displayHandle`. Only the handle matters here; the rest is the minimum a
    /// `DesktopSession` needs to round-trip.
    #[cfg(unix)]
    fn plant_session_metadata(session_id: &str, display_handle: &str) {
        use ah_domain_types::desktop_session::{
            DesktopSession, DesktopSessionState, ExecutionMode, RemoteView, RemoteViewState,
        };

        super::super::session::save_metadata(&DesktopSession {
            session_id: session_id.to_string(),
            host_id: host_id_for_session(session_id),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: "tester".to_string(),
            display_handle: display_handle.to_string(),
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
        })
        .expect("plant the session's metadata");
    }

    /// The *wiring*: a started host's environment names the display that
    /// **this session's own metadata** records, and names none when the
    /// metadata records none.
    ///
    /// This is the half that `rustdesk_provider`'s tests cannot reach. They
    /// stop at the provider's own API — `with_session_display(":98")` in,
    /// `DISPLAY=:98` out — so every one of them still passed with the
    /// [`session_display_handle`] lookup and its [`build_provider`] call
    /// deleted, which is to say the path from a session's persisted
    /// `displayHandle` to the spawned child had no test at all. Deleting that
    /// call is the mutation this test exists to fail.
    ///
    /// It is asserted on the **child's own recorded environment**, dumped by
    /// the fake host after `exec` (see
    /// [`write_env_recording_fake_host`](super::super::remote_view_registry::tests::write_env_recording_fake_host)),
    /// because that is the only artefact a provider that computed the right
    /// variables and forgot to apply them cannot produce.
    ///
    /// Both arms, on two sessions started from the same parent process:
    ///
    /// - a session whose handle names a display — the child carries `DISPLAY`
    ///   **and** the `XDG_SESSION_TYPE` it implies;
    /// - a session whose handle names none (`unknown-display`) — the child
    ///   carries neither, and in particular does not carry the *other*
    ///   session's display, so the host reports the truth and a viewer gets an
    ///   honest refusal instead of an empty surface.
    ///
    /// The first arm now has to make its display *exist*: `load_metadata`
    /// suppresses a handle whose display is provably gone, so a fixture that
    /// merely writes `:98` into a file is a session with a dead display and
    /// must — correctly — be told nothing. `X11SocketDirGuard` gives the test
    /// its own socket root so it can say which of the two it means; a third arm
    /// below says the other one.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn the_started_host_is_told_this_sessions_display_and_no_one_elses() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            MetadataDirGuard, RegistryDirGuard, RustdeskBinGuard, X11SocketDirGuard, fake_host_env,
            write_env_recording_fake_host,
        };

        let _registry = RegistryDirGuard::new();
        let _metadata = MetadataDirGuard::new();
        let x11 = X11SocketDirGuard::new();

        let config_for = |session: &str| RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id_for_session(session),
            access_token: None,
            web_client_url: None,
        };

        // Arm 1 — the session's metadata names a display, and that display is
        // there. The listener is held for the whole arm: the liveness check
        // `connect`s, so a socket nobody is listening on is a dead display.
        let _x98 = x11.listen(98);
        let seeing = tempfile::tempdir().expect("tempdir");
        plant_session_metadata("d-seeing", ":98");
        let seeing_env = {
            let _bin = RustdeskBinGuard::new(&write_env_recording_fake_host(seeing.path()));
            start_surface("d-seeing", &config_for("d-seeing")).unwrap();
            let env = fake_host_env(seeing.path());
            assert!(stop_surface("d-seeing").unwrap());
            env
        };

        assert!(
            seeing_env.lines().any(|line| line == "DISPLAY=:98"),
            "the host was not told the display its own session records:\n{seeing_env}"
        );
        assert!(
            seeing_env.lines().any(|line| line == "XDG_SESSION_TYPE=x11"),
            "the host was not told the session type that display implies:\n{seeing_env}"
        );

        // Arm 2 — the four shapes of "this session has no display": the Linux
        // sentinel, the Darwin sentinel, no metadata file at all, and a handle
        // that names a display which is *gone*.
        //
        // The third must still *start*: the display only makes a remote view
        // work better, so a session that was never persisted has to get a
        // surface anyway rather than lose one it used to get.
        //
        // The fourth is the one this arm was extended for. `:99` is spelled
        // exactly like arm 1's live display and resolves under the same
        // private socket root, where nothing has bound it — so the difference
        // between "told `DISPLAY=:98` + `XDG_SESSION_TYPE=x11`" and "told
        // nothing" is decided by whether the display is there, which is the
        // whole claim. Declaring `x11` for a display that has died pushes an
        // *authenticated* viewer past RustDesk's display-server gate
        // (`connection.rs:1562`-`:1574`) and into an empty surface; declaring
        // nothing gets it refused at login with the accurate reason.
        for (session, handle) in [
            ("d-blind-linux", Some("unknown-display")),
            ("d-blind-darwin", Some("macos-aqua")),
            ("d-blind-absent", None),
            ("d-blind-dead", Some(":99")),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            if let Some(handle) = handle {
                plant_session_metadata(session, handle);
            }
            let blind_env = {
                let _bin = RustdeskBinGuard::new(&write_env_recording_fake_host(dir.path()));
                start_surface(session, &config_for(session)).unwrap_or_else(|error| {
                    panic!("{session} must still get a surface without a display: {error}")
                });
                let env = fake_host_env(dir.path());
                assert!(stop_surface(session).unwrap());
                env
            };

            assert!(
                !blind_env.contains("DISPLAY=:98"),
                "{session} was handed another session's display:\n{blind_env}"
            );
            // Asserted as *inheritance*, not as absence: the child inherits
            // this test process's environment, and on a Linux developer box
            // that already carries `XDG_SESSION_TYPE=tty` and possibly a
            // `DISPLAY`. What must hold is that nothing was *added* — so
            // whatever the child sees is exactly what this process sees,
            // including seeing nothing.
            for key in ["DISPLAY", "WAYLAND_DISPLAY", "XDG_SESSION_TYPE"] {
                let inherited = std::env::var(key).ok();
                let child = blind_env
                    .lines()
                    .find_map(|line| line.strip_prefix(&format!("{key}=")))
                    .map(str::to_string);
                assert_eq!(
                    child, inherited,
                    "{session} names no display, so {key} must be passed through \
                     untouched:\n{blind_env}"
                );
            }
        }
    }

    /// Session-scoping, end to end: two desktop sessions own two independent
    /// surfaces, neither sees the other's, and stopping one leaves the other's
    /// host process running.
    ///
    /// This is the property the retired global surface could not have: there
    /// was one state file and one host, so "stop" was unscoped by construction.
    ///
    /// Both hosts are real `fork`/`exec`'d children — the point being that this
    /// is not state bookkeeping over nothing — but they are the injected fake,
    /// not `rustdesk`.
    ///
    /// Only session A's surface is *started* through [`start_surface`]. Session
    /// B's is registered directly, with its own real child, because
    /// `start_surface` now refuses a second concurrent RustDesk host: measured
    /// on Linux at RustDesk 1.4.6, starting one closes the incumbent and both
    /// die (see [`rustdesk_provider`](super::super::rustdesk_provider), finding
    /// 6). That refusal is asserted by
    /// [`a_second_rustdesk_surface_is_refused_while_another_sessions_host_is_live`].
    /// What *this* test proves is unchanged and is registry-level: one entry
    /// and one PID set per session, and a teardown that signals only its own.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn two_sessions_own_independent_surfaces_and_stops_do_not_cross() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, write_fake_host,
        };

        let _guard = RegistryDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = write_fake_host(dir.path());
        let _bin = RustdeskBinGuard::new(&fake);

        let config_for = |session: &str| RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id_for_session(session),
            access_token: None,
            web_client_url: None,
        };

        let a = start_surface("session-a", &config_for("session-a")).unwrap();

        // Let go right away, as `start_surface` lets its hosts go: the reaper
        // then owns the pid, and `child_state` sees the host reaped once it is
        // stopped.
        let host_b = ah_proc_contain::ReapOnDrop::spawn(
            std::process::Command::new(&fake)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .expect("spawn session-b's host");
        let host_b_pid = host_b.id();
        drop(host_b);
        let b = SessionSurfaceEntry {
            session_id: "session-b".to_string(),
            provider: RemoteViewProvider::Rustdesk,
            config: config_for("session-b"),
            status: RemoteViewStatus {
                provider: RemoteViewProvider::Rustdesk,
                state: ah_domain_types::remote_view::RemoteViewConnectionState::Connected,
                viewer_count: 0,
                host_pid: Some(host_b_pid),
            },
            pids: vec![host_b_pid],
            dialable_id: Some("199058877".to_string()),
        };
        remote_view_registry::register(&b).unwrap();

        let pid_a = *a.pids.first().expect("session-a host PID");
        let pid_b = *b.pids.first().expect("session-b host PID");
        assert_ne!(pid_a, pid_b, "both sessions shared one host process");
        assert!(pid_a > 1 && pid_b > 1, "sentinel PIDs: {pid_a} / {pid_b}");
        assert_eq!(child_state(pid_a), ChildState::Running);
        assert_eq!(child_state(pid_b), ChildState::Running);

        // Neither session's status reports the other's surface.
        assert_eq!(
            surface_state("session-a").unwrap().unwrap().pids,
            vec![pid_a]
        );
        assert_eq!(
            surface_state("session-b").unwrap().unwrap().pids,
            vec![pid_b]
        );

        // Stopping A must terminate only A's host.
        assert!(stop_surface("session-a").unwrap());

        assert_eq!(
            child_state(pid_a),
            ChildState::Exited,
            "session-a's host survived its own stop"
        );
        assert_eq!(
            child_state(pid_b),
            ChildState::Running,
            "stopping session-a killed session-b's host: the surface is not session-scoped"
        );
        assert!(surface_state("session-a").unwrap().is_none());
        assert_eq!(
            surface_state("session-b").unwrap().unwrap().pids,
            vec![pid_b],
            "session-b lost its surface entry when session-a stopped"
        );

        // And B can still be stopped independently afterwards.
        assert!(stop_surface("session-b").unwrap());
        assert_eq!(child_state(pid_b), ChildState::Exited);
        assert!(surface_state("session-b").unwrap().is_none());
    }

    /// Starting a RustDesk host while *another* session already has a live one
    /// must be refused, and must leave that session's host untouched.
    ///
    /// The refusal is not caution about an unmeasured risk. Measured on a Linux
    /// guest at RustDesk 1.4.6 on 2026-09-21 (see
    /// [`rustdesk_provider`](super::super::rustdesk_provider), finding 6): the
    /// second `rustdesk --server` finds `/tmp/RustDesk/ipc` occupied, sends the
    /// incumbent `Data::Close` and exits `255` — so *both* hosts die and the
    /// first session silently loses its remote view. Declining is the only
    /// outcome in which anyone still has one.
    ///
    /// Non-vacuous in both halves: without the guard, `start_surface` returns
    /// `Ok` here, and it is the *other* session's host that a real RustDesk
    /// would have killed, so the surviving-host assertion is what a regression
    /// would break in production.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn a_second_rustdesk_surface_is_refused_while_another_sessions_host_is_live() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, write_fake_host,
        };

        let _guard = RegistryDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));

        let config_for = |session: &str| RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id_for_session(session),
            access_token: None,
            web_client_url: None,
        };

        let first = start_surface("rd-first", &config_for("rd-first")).unwrap();
        let pid_first = *first.pids.first().expect("the first host's PID");

        let err = start_surface("rd-second", &config_for("rd-second"))
            .expect_err("a second concurrent RustDesk host must be refused");

        assert!(
            err.to_string().contains("rd-first"),
            "the refusal must name the session that owns the live host: {err}"
        );
        assert_eq!(
            child_state(pid_first),
            ChildState::Running,
            "the refused start killed the other session's host"
        );
        assert_eq!(
            surface_state("rd-first").unwrap().unwrap().pids,
            vec![pid_first],
            "the refused start disturbed the other session's entry"
        );
        assert!(
            surface_state("rd-second").unwrap().is_none(),
            "a refused start left a surface entry behind"
        );

        assert!(stop_surface("rd-first").unwrap());
        assert_eq!(child_state(pid_first), ChildState::Exited);
    }

    /// Two *genuinely concurrent* starts must leave exactly one RustDesk host
    /// on the machine, and the one that is refused must not have disturbed the
    /// one that won.
    ///
    /// This is the property
    /// [`a_second_rustdesk_surface_is_refused_while_another_sessions_host_is_live`]
    /// does **not** establish. That test starts the two surfaces in sequence,
    /// so the first one's registry entry is already on disk when the second
    /// one looks — and a check against an entry that is already there is the
    /// easy case. The case that mattered in production is the other one: the
    /// entry is not written until the host has been spawned and has survived
    /// its settle window, hundreds of milliseconds after the check, so two
    /// `ah` processes that both looked inside that window both passed, both
    /// spawned, and upstream's destructive path ran anyway.
    ///
    /// The overlap is not left to luck in two ways. A [`Barrier`] releases
    /// both attempts at the same instant, and the test then *asserts* that the
    /// refused attempt began before the successful one had returned — i.e.
    /// before its surface entry existed — so a run in which the two happened
    /// not to overlap fails loudly instead of passing vacuously. That window
    /// is real and wide: the winner spends
    /// [`STARTUP_SETTLE`](super::super::rustdesk_provider) inside
    /// `start_surface` while the loser is refused in microseconds.
    ///
    /// Repeated, because one race proves nothing about a race.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn concurrent_starts_leave_exactly_one_rustdesk_host() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, write_fake_host,
        };
        use std::sync::Barrier;
        use std::time::Instant;

        let _guard = RegistryDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));

        let config_for = |session: &str| RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id_for_session(session),
            access_token: None,
            web_client_url: None,
        };

        /// Enough rounds that a mechanism which merely narrows the window
        /// cannot get through all of them; the test binary is also run
        /// repeatedly in CI for the same reason.
        const ROUNDS: usize = 8;

        for round in 0..ROUNDS {
            let sessions = [format!("race-{round}-a"), format!("race-{round}-b")];
            let barrier = Barrier::new(sessions.len());

            let attempts: Vec<(String, Instant, Instant, Result<SessionSurfaceEntry>)> =
                std::thread::scope(|scope| {
                    let handles: Vec<_> = sessions
                        .iter()
                        .map(|session| {
                            let barrier = &barrier;
                            let config_for = &config_for;
                            scope.spawn(move || {
                                barrier.wait();
                                let entered = Instant::now();
                                let result = start_surface(session, &config_for(session));
                                (session.clone(), entered, Instant::now(), result)
                            })
                        })
                        .collect();
                    handles.into_iter().map(|h| h.join().expect("attempt")).collect()
                });

            let (winners, losers): (Vec<_>, Vec<_>) =
                attempts.iter().partition(|(_, _, _, result)| result.is_ok());
            assert_eq!(
                winners.len(),
                1,
                "round {round}: {} of {} concurrent RustDesk starts succeeded; exactly one \
                 host may exist per machine, because upstream's second host closes the first",
                winners.len(),
                attempts.len()
            );

            let (winner, _, winner_finished, winner_result) = winners[0];
            let (loser, loser_entered, _, loser_result) = losers[0];
            assert!(
                loser_entered < winner_finished,
                "round {round}: the refused attempt only began after the successful one had \
                 already registered its surface, so this round raced nothing"
            );

            let error = loser_result.as_ref().expect_err("the refused attempt");
            assert!(
                error.to_string().contains(winner.as_str()),
                "round {round}: the refusal must name the session holding the machine: {error}"
            );

            let winner_pid = *winner_result
                .as_ref()
                .expect("the winning entry")
                .pids
                .first()
                .expect("the winner's host PID");
            assert_eq!(
                child_state(winner_pid),
                ChildState::Running,
                "round {round}: the refused start killed the winner's host — the very outcome \
                 the machine-wide claim exists to prevent"
            );
            assert_eq!(
                surface_state(winner).unwrap().unwrap().pids,
                vec![winner_pid],
                "round {round}: the winner's surface entry did not survive the refusal"
            );
            assert!(
                surface_state(loser).unwrap().is_none(),
                "round {round}: the refused start left a surface entry behind"
            );

            assert!(stop_surface(winner).unwrap());
            assert_eq!(child_state(winner_pid), ChildState::Exited);
        }
    }

    /// The machine-wide claim must survive the `ah` process that made it — a
    /// CLI that exits seconds later while the detached host runs on — and must
    /// **not** survive its host. Both halves in one test, because getting
    /// either one alone is easy and useless: a claim that dies with `ah`
    /// guards nothing, and a claim that never dies wedges the machine for
    /// good the first time a host crashes.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn the_claim_outlives_its_ah_process_but_not_its_host() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, child_exited, write_fake_host,
        };
        use super::super::rustdesk_host_claim::tests::{A_DEAD_STARTER, plant_claim};

        let _guard = RegistryDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));

        let config_for = |session: &str| RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id_for_session(session),
            access_token: None,
            web_client_url: None,
        };

        let holder = start_surface("d-holder", &config_for("d-holder")).unwrap();
        let holder_pid = *holder.pids.first().expect("the holder's host PID");

        // Stand in for the `ah` process that made the claim having exited:
        // rewrite the claim with a starter that no longer runs, leaving the
        // live surface entry as the only thing vouching for it.
        plant_claim("d-holder", std::process::id(), A_DEAD_STARTER);

        let refused = start_surface("d-next", &config_for("d-next"))
            .expect_err("the claim must outlive the process that made it");
        assert!(
            refused.to_string().contains("d-holder"),
            "the refusal must name the holder: {refused}"
        );
        assert_eq!(
            child_state(holder_pid),
            ChildState::Running,
            "the refused start killed the holder's host"
        );
        // And the incumbent must still *hold* the machine afterwards. A rule
        // that trusted only the claim's maker would have let this refused
        // attempt take the claim from `d-holder` and then release it on its
        // way out, leaving a live host that owns nothing — so the next caller
        // would be gated by the entry check alone, which is the check this
        // whole mechanism exists to stop relying on.
        assert_eq!(
            super::super::rustdesk_host_claim::holder().as_deref(),
            Some("d-holder"),
            "the refused start took the machine claim away from the live session"
        );

        // Now the host dies without any teardown running — a crash, or the
        // machine's `rustdesk` being killed from outside. The entry is left
        // behind, stale, and the claim's maker is still gone. Nothing will
        // ever run a teardown for `d-holder`, so if the claim were not
        // reclaimable the machine would be wedged permanently.
        remote_view_registry::terminate_pids(&[holder_pid]);
        assert!(child_exited(holder_pid), "leaked host {holder_pid}");

        let recovered = start_surface("d-after-crash", &config_for("d-after-crash"))
            .expect("a claim whose host is gone must not wedge the machine");
        let recovered_pid = *recovered.pids.first().expect("the new host's PID");
        assert_eq!(child_state(recovered_pid), ChildState::Running);
        assert_eq!(
            surface_state("d-after-crash").unwrap().unwrap().pids,
            vec![recovered_pid]
        );

        assert!(stop_surface("d-after-crash").unwrap());
        assert_eq!(child_state(recovered_pid), ChildState::Exited);
        // The holder's stale entry is the crash's other leftover.
        assert!(stop_surface("d-holder").unwrap());
    }

    /// An entry that cannot be parsed must **block a start** and must **never
    /// be acted on by the reaper**. The two are opposite answers to the same
    /// doubt, and both are correct: refusing to start costs an error message,
    /// while reaping an entry nobody can read means signalling PIDs read out
    /// of a file whose contents are not trustworthy.
    ///
    /// Before this, `list()` dropped unparseable entries for both callers, so
    /// a corrupted entry belonging to a live RustDesk session did not block a
    /// start — and starting is what closes the incumbent's host.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn a_corrupt_entry_blocks_a_start_but_is_never_reaped() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, SessionsDirGuard, write_fake_host,
        };

        let surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));

        let config_for = |session: &str| RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id_for_session(session),
            access_token: None,
            web_client_url: None,
        };

        // Exactly what a half-written or tampered entry looks like: the
        // session id is still legible in the file name, the contents are not.
        let corrupt = surfaces.path().join("remote-view-d-corrupt.json");
        std::fs::write(&corrupt, "{\"sessionId\": \"d-corrupt\", \"pids\": [").unwrap();

        let refused = start_surface("d-mine", &config_for("d-mine"))
            .expect_err("an unreadable entry must not be assumed harmless");
        assert!(
            refused.to_string().contains("d-corrupt"),
            "the refusal must name the entry that cannot be read: {refused}"
        );
        assert!(
            surface_state("d-mine").unwrap().is_none(),
            "a refused start left a surface entry behind"
        );

        // The reaper reads the same directory and must reach the opposite
        // conclusion: it kills, so it acts only on what it understands.
        assert_eq!(
            reap_orphaned_surfaces().expect("sweep"),
            0,
            "the reaper acted on an entry it could not read"
        );
        assert!(
            corrupt.exists(),
            "the reaper removed an entry it could not read"
        );

        // The refused start released the machine-wide claim on its way out, so
        // once the unreadable entry is gone a start succeeds — the refusal is
        // a refusal, not a wedge.
        std::fs::remove_file(&corrupt).unwrap();
        let mine = start_surface("d-mine", &config_for("d-mine"))
            .expect("the refused start held on to the machine");
        let mine_pid = *mine.pids.first().expect("host PID");
        assert!(stop_surface("d-mine").unwrap());
        assert_eq!(child_state(mine_pid), ChildState::Exited);
    }

    /// A started RustDesk surface records the id a viewer must dial, asked of
    /// the binary itself with `--get-id` against that session's config root.
    ///
    /// This is the gap the module docs used to record as unanswerable: the
    /// surface was registered with no address on it, which is a remote view
    /// nobody can reach. The value is not synthesised here — the fake host
    /// prints it, exactly as the measured RustDesk 1.4.6 does — so a provider
    /// that stopped asking, or asked with the wrong argv, records `None` and
    /// fails this test.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn a_started_surface_records_the_id_a_viewer_dials() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, write_fake_host,
        };

        let _guard = RegistryDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));

        let entry = start_surface(
            "rd-dial",
            &RemoteViewConfig {
                provider: RemoteViewProvider::Rustdesk,
                server_endpoint: "relay.example.com:21116".to_string(),
                host_id: host_id_for_session("rd-dial"),
                access_token: None,
                web_client_url: None,
            },
        )
        .unwrap();

        assert_eq!(entry.dialable_id.as_deref(), Some("199058877"));
        // And it is persisted, so a later `status` from another process answers
        // "what do I dial?" too.
        assert_eq!(
            surface_state("rd-dial").unwrap().unwrap().dialable_id.as_deref(),
            Some("199058877")
        );
        assert_eq!(
            status_payload("rd-dial", surface_state("rd-dial").unwrap().as_ref())["dialableId"],
            serde_json::json!("199058877"),
            "the status payload must carry the dialable id"
        );

        assert!(stop_surface("rd-dial").unwrap());
    }

    /// A host this process started and then stopped is not left as its zombie.
    ///
    /// `start_surface` lets the provider go once the surface is registered, and
    /// `stop_surface` ends the host through the registry's pids, which only
    /// signals. Nothing waited for the host, so in a long-lived process — the
    /// desktop MCP server serving `RemoteViewStart`/`RemoteViewStop` — every
    /// stopped host stayed a zombie
    /// (`issues/2026-11-03-long-lived-ah-processes-leave-a-zombie-for-every-helper-they-start-and-drop.org`,
    /// case 3; `specs/Auto-Daemonization.md` § "Reaping what a long-lived
    /// process spawns"). The check reads this process's children and never
    /// calls `waitpid`, so it never reaps the host it inspects.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn a_stopped_surface_leaves_no_zombie_host_in_the_process_that_started_it() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, write_fake_host,
        };
        use ah_test_process_tree::children::{assert_reaped_within_budget, is_live_child};

        let _guard = RegistryDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&write_fake_host(dir.path()));

        let entry = start_surface(
            "rd-reap",
            &RemoteViewConfig {
                provider: RemoteViewProvider::Rustdesk,
                server_endpoint: "relay.example.com:21116".to_string(),
                host_id: host_id_for_session("rd-reap"),
                access_token: None,
                web_client_url: None,
            },
        )
        .unwrap();
        let pids = entry.pids.clone();
        assert!(!pids.is_empty(), "a started surface records its host pids");
        for &pid in &pids {
            assert!(
                is_live_child(pid),
                "the host {pid} must keep running once start_surface returns"
            );
        }

        assert!(stop_surface("rd-reap").unwrap());

        assert_reaped_within_budget(&pids, "remote-view hosts after stop_surface");
    }

    /// Liveness of a host this test process spawned and let go.
    #[cfg(unix)]
    #[derive(Debug, PartialEq, Eq)]
    enum ChildState {
        Running,
        Exited,
    }

    /// Whether `pid` has exited, giving a just-signalled host a moment to.
    /// Never waits for it: see
    /// [`child_exited`](super::super::remote_view_registry::tests::child_exited).
    #[cfg(unix)]
    fn child_state(pid: u32) -> ChildState {
        if super::super::remote_view_registry::tests::child_exited(pid) {
            ChildState::Exited
        } else {
            ChildState::Running
        }
    }

    /// A surface must never be registered for a provider that launched nothing.
    /// This is the guard that makes "report a PID" load-bearing: the old
    /// state-tracking stub reported `Some(0)` with no process, and that shape
    /// can no longer produce a registered surface.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn a_provider_that_launches_nothing_registers_no_surface() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{RegistryDirGuard, RustdeskBinGuard};

        let _guard = RegistryDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let _bin = RustdeskBinGuard::new(&dir.path().join("not-installed"));

        let result = start_surface(
            "session-nohost",
            &RemoteViewConfig {
                provider: RemoteViewProvider::Rustdesk,
                server_endpoint: "relay.example.com:21116".to_string(),
                host_id: host_id_for_session("session-nohost"),
                access_token: None,
                web_client_url: None,
            },
        );

        assert!(
            result.is_err(),
            "a failed launch must not register a surface"
        );
        assert!(
            surface_state("session-nohost").unwrap().is_none(),
            "a failed launch left a surface entry behind"
        );
    }

    /// Every verb must name its session. With neither `--session` nor the env
    /// var, there is no "the" surface to fall back to.
    #[test]
    #[serial_test::serial(env, desktop_session_env)]
    fn an_unnamed_session_is_refused() {
        let _env = crate::test_env::EnvSnapshot::take();
        let env_var = EntityKind::Desktop.env_var();
        let previous = std::env::var_os(env_var);
        unsafe { std::env::remove_var(env_var) };

        let err = resolve_session_key(None).expect_err("an unnamed surface must be refused");

        unsafe {
            if let Some(value) = previous {
                std::env::set_var(env_var, value);
            }
        }
        assert!(err.to_string().contains("--session"), "{err}");
    }

    /// The registry key is the canonical `sessionId`, even when the caller
    /// names the session by its nickname — two nicknames must not be able to
    /// alias two surfaces onto one key or one surface onto two.
    #[test]
    #[serial_test::serial(env, desktop_session_env)]
    fn a_session_name_resolves_to_its_session_id() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_automation_sessions::{NewEntity, read_process_info};
        use std::time::Duration;

        let dir = tempfile::tempdir().expect("tempdir");
        let previous_dir = std::env::var_os("AH_AUTOMATION_SESSIONS_DIR");
        unsafe { std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", dir.path()) };

        let self_pid = std::process::id();
        let start_time = read_process_info(self_pid)
            .ok()
            .flatten()
            .map(|info| info.start_time)
            .expect("own process info");
        let registry = Registry::open(EntityKind::Desktop).unwrap();
        registry
            .register(NewEntity {
                id: "d-canonical-id".to_string(),
                name: Some("my-desk".to_string()),
                profile: "local".to_string(),
                pid: self_pid,
                pid_start_time: start_time,
                owner_pid: self_pid,
                owner_pid_start_time: start_time,
                rpc_endpoint: None,
                idle_timeout: Duration::from_secs(600),
            })
            .unwrap();

        let by_name = resolve_session_key(Some("my-desk"));
        let by_id = resolve_session_key(Some("d-canonical-id"));
        let unknown = resolve_session_key(Some("d-does-not-exist"));

        unsafe {
            match previous_dir {
                Some(value) => std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", value),
                None => std::env::remove_var("AH_AUTOMATION_SESSIONS_DIR"),
            }
        }

        assert_eq!(by_name.unwrap(), "d-canonical-id");
        assert_eq!(by_id.unwrap(), "d-canonical-id");
        assert!(unknown.is_err(), "an unknown session must be refused");
    }

    /// The backstop for the one teardown path that cannot be wired: a session
    /// host killed outright runs no cleanup, and its host is detached, so only
    /// this sweep can reach it. A *live* session's surface must survive the
    /// same sweep untouched — a reaper that cannot tell the two apart would
    /// kill the surface an operator is using.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry, desktop_session_env)]
    fn an_orphaned_surface_is_reaped_and_a_live_session_keeps_its_own() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::remote_view_registry::tests::{
            RegistryDirGuard, RustdeskBinGuard, SessionsDirGuard, child_exited, write_fake_host,
        };
        use ah_automation_sessions::{NewEntity, read_process_info};
        use std::time::Duration;

        let _surfaces = RegistryDirGuard::new();
        let _sessions = SessionsDirGuard::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = write_fake_host(dir.path());
        let _bin = RustdeskBinGuard::new(&fake);

        // One session that genuinely exists (this test process stands in for
        // its host), and one id the desktop registry has never heard of —
        // which is exactly what a SIGKILLed host leaves behind, because the
        // registry garbage-collects a registration whose PID no longer
        // resolves.
        let self_pid = std::process::id();
        let start_time = read_process_info(self_pid)
            .ok()
            .flatten()
            .map(|info| info.start_time)
            .expect("own process info");
        Registry::open(EntityKind::Desktop)
            .unwrap()
            .register(NewEntity {
                id: "d-live".to_string(),
                name: None,
                profile: "local".to_string(),
                pid: self_pid,
                pid_start_time: start_time,
                owner_pid: self_pid,
                owner_pid_start_time: start_time,
                rpc_endpoint: None,
                idle_timeout: Duration::from_secs(600),
            })
            .unwrap();

        let config_for = |session: &str| RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id_for_session(session),
            access_token: None,
            web_client_url: None,
        };
        let live = start_surface("d-live", &config_for("d-live")).unwrap();
        // The orphan's surface is registered directly, with its own real child:
        // `start_surface` refuses a second concurrent RustDesk host, because
        // upstream's second host closes the first (measured — see
        // [`rustdesk_provider`](super::super::rustdesk_provider), finding 6).
        // The sweep under test reads the registry, so a directly-registered
        // entry is the same input either way.
        // Let go right away, as `start_surface` lets its hosts go, so the
        // reaper owns the pid.
        let orphan_child = ah_proc_contain::ReapOnDrop::spawn(
            std::process::Command::new(&fake)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .expect("spawn the orphan's host");
        let orphan_child_pid = orphan_child.id();
        drop(orphan_child);
        let orphan = SessionSurfaceEntry {
            session_id: "d-orphan".to_string(),
            provider: RemoteViewProvider::Rustdesk,
            config: config_for("d-orphan"),
            status: RemoteViewStatus {
                provider: RemoteViewProvider::Rustdesk,
                state: ah_domain_types::remote_view::RemoteViewConnectionState::Connected,
                viewer_count: 0,
                host_pid: Some(orphan_child_pid),
            },
            pids: vec![orphan_child_pid],
            dialable_id: Some("199058877".to_string()),
        };
        remote_view_registry::register(&orphan).unwrap();
        let live_pid = *live.pids.first().expect("live host PID");
        let orphan_pid = *orphan.pids.first().expect("orphan host PID");

        let reaped = reap_orphaned_surfaces().expect("sweep");

        assert_eq!(reaped, 1, "exactly the orphan must be reaped");
        assert!(
            surface_state("d-orphan").unwrap().is_none(),
            "the orphaned surface entry survived the sweep"
        );
        assert!(
            child_exited(orphan_pid),
            "the orphaned host {orphan_pid} is still running: it is unreachable \
             through the CLI, so nothing else will ever stop it"
        );
        assert_eq!(
            surface_state("d-live").unwrap().unwrap().pids,
            vec![live_pid],
            "the live session lost its surface to the sweep"
        );

        // Cleanup: the live host is deliberately still running.
        assert!(stop_surface("d-live").unwrap());
        assert!(child_exited(live_pid), "leaked host {live_pid}");
    }
}
