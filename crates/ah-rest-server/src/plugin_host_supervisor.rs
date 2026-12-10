// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The experimental Plugin Host **supervisor** (Plugin-Framework X8a): the
//! production glue that makes a DEPLOYED `ah-rest-server` auto-serve live plugin
//! frames.
//!
//! Behind `experimental.plugins`, the server spawns exactly ONE plugin-host
//! subprocess (the [`crate::plugin_frames`] hub is fed from it, not from a test
//! push) and supervises it:
//!
//!   - **spawn** the host `serve` entry (`tsx js-libs/plugin-host/src/serve.ts`)
//!     as a child, owning its stdio pipe;
//!   - **stream in** the host's newline-delimited Plugin Protocol messages on the
//!     child's stdout (`hello`, `panel/web/frame`, `panel/tui/frame`,
//!     `slot/frame`, `slot/upsert`, `inbox/upsert`, `inbox/retract`,
//!     `activity/item`) and push each into the shared [`plugin_frame_hub`], so the
//!     existing SSE routes now auto-emit from a LIVE host; and tell the hub when
//!     the child is down, so the status row widgets of its plugins take no space;
//!   - **route back** browser `contribution/event` POSTs (buffered on the hub) to
//!     the child's stdin, closing the LiveView round-trip, and write the core's
//!     own notifications there too (`plugin/options` when a configuration reload
//!     changes a plugin's option values, protocol 1.2);
//!   - **answer the host's requests**: a `sessions/query` line (protocol 1.3,
//!     the `sessions.read` capability) is decided against the grants the
//!     tenant's `hello` declared and answered with one `sessions/result` line
//!     on the child's stdin, from the server's session store for that tenant
//!     only ([`crate::plugin_sessions`]); and a `service/invoke` line whose
//!     provider is a core provider (protocol 1.6, `core:github`) is decided
//!     against the `consumes` the tenant's `hello` declared, answered by the
//!     server's own provider with the server's own credential, and its
//!     `service/result` written back the same way
//!     ([`crate::plugin_core_services`]); and a `repositories/query` line
//!     (protocol 1.7, the `repositories.read` capability) is decided against
//!     that tenant's grants and answered from the repository state fetcher's
//!     model of its organization only ([`crate::plugin_repositories`]), and
//!     so is a `repositories/compare` line (protocol 1.8);
//!   - **pass on the fetcher's change notices** (protocol 1.8): a
//!     `repositories/changed` notice for a `(tenant, plugin)` is written to
//!     the running generation only when that generation's `hello` for the
//!     tenant granted the plugin `repositories.read`; one sent while no
//!     generation runs, or past a full queue, is dropped (notices are not
//!     durable);
//!   - **tell each generation the TUI boxes**: the dashboard's
//!     `contribution/resize` POSTs are forwarded once the child has said
//!     `hello`, and right after that handshake the child is first told the last
//!     box the hub kept per tenant and contribution, so a plugin knows its box
//!     after any host restart (PF-AREQ3, `specs/Plugin-Framework.md` § Box size);
//!   - **supervise**: a crash restarts the child with exponential backoff (frames
//!     resume); a clean server shutdown terminates the child (no orphan).
//!
//! When the gate is off, [`PluginHostSupervisor::spawn_if_enabled`] returns `None`
//! — no host is spawned and the routes stay `404` — so the default product is
//! byte-identical.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_plugin_protocol::activity::{ActivityLimits, build_activity_feed};
use ah_plugin_protocol::extensions::DeploymentTier;
use ah_plugin_protocol::inbox::InboxModel;
use ah_plugin_protocol::messages::{
    ActivityItem, ActivityItemParams, HelloParams, InboxRetractParams, InboxUpsertParams,
    PanelTuiFrameParams, PanelWebFrameParams, PluginOptionsParams, SlotFrameParams,
    SlotUpsertParams,
};
use ah_plugin_protocol::plugin_options::PLUGIN_OPTIONS_METHOD;
use ah_plugin_protocol::relay::HostPlugin;
use ah_plugin_protocol::slot::{declared_panel_titles, declared_status_bar_widgets};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::plugin_core_services::{CoreServiceDecision, CoreServiceGrants};
use crate::plugin_frames::{
    ContributionResizeRecord, ViewerCloseRecord, ViewerLine, ViewerOpenRecord, plugin_frame_hub,
};
use crate::plugin_repositories::{CompareDecision, RepositoriesDecision, RepositoriesGrants};
use crate::plugin_sessions::{SessionsDecision, SessionsGrants};

/// Where the supervisor finds the host `serve` entry, its runner, and the plugin
/// package set to load. Resolved from env with best-effort repo-relative defaults
/// so the flag-gated experimental path works out of a source checkout.
#[derive(Debug, Clone)]
pub struct PluginHostConfig {
    /// Directory scanned for plugin packages (the host loads these).
    pub plugins_dir: PathBuf,
    /// The TypeScript runner used to launch the `.ts` serve entry (`tsx`).
    pub tsx_bin: PathBuf,
    /// The host serve entry module (`js-libs/plugin-host/src/serve.ts`).
    pub serve_entry: PathBuf,
    /// Whether the deployment is commercial-tier (gates the activity feed).
    pub commercial: bool,
    /// Base backoff between crash restarts (doubles each attempt).
    pub backoff_base: Duration,
    /// Backoff ceiling.
    pub backoff_max: Duration,
}

impl PluginHostConfig {
    /// Resolve the config from the environment, returning `None` when no plugins
    /// directory is configured (so the server simply does not spawn a host).
    ///
    /// - `AH_PLUGIN_HOST_PLUGINS_DIR` — required; the plugin package set.
    /// - `AH_PLUGIN_HOST_TSX_BIN` — the `tsx` runner (default: search upward for
    ///   `node_modules/.bin/tsx`).
    /// - `AH_PLUGIN_HOST_SERVE_ENTRY` — the serve entry (default: search upward
    ///   for `js-libs/plugin-host/src/serve.ts`).
    pub fn from_env() -> Option<Self> {
        let plugins_dir = std::env::var_os("AH_PLUGIN_HOST_PLUGINS_DIR").map(PathBuf::from)?;
        let tsx_bin = std::env::var_os("AH_PLUGIN_HOST_TSX_BIN")
            .map(PathBuf::from)
            .or_else(|| find_upwards("node_modules/.bin/tsx"))?;
        let serve_entry = std::env::var_os("AH_PLUGIN_HOST_SERVE_ENTRY")
            .map(PathBuf::from)
            .or_else(|| find_upwards("js-libs/plugin-host/src/serve.ts"))?;
        Some(Self {
            plugins_dir,
            tsx_bin,
            serve_entry,
            commercial: crate::plugin_frames::plugin_commercial_enabled(),
            backoff_base: Duration::from_millis(100),
            backoff_max: Duration::from_secs(10),
        })
    }
}

/// Search upward from the current working directory for a relative path.
fn find_upwards(rel: &str) -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        let candidate = dir.join(rel);
        if candidate.exists() {
            return Some(candidate);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// A running, supervised plugin-host subprocess. Dropping the handle (or calling
/// [`Self::shutdown`]) terminates the child — no orphan survives the server.
pub struct PluginHostSupervisor {
    shutdown_tx: watch::Sender<bool>,
    /// Reload generation counter (X8c). Bumping it makes the supervisor gracefully
    /// stop the current child and re-spawn it, so `serve.ts` re-discovers the plugin
    /// set from `plugins_dir` — the mechanism that makes a freshly-installed extra
    /// go LIVE in the running host.
    reload_tx: watch::Sender<u64>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// The current child's PID (for supervision assertions); `None` while no child
    /// is running (between a crash and its restart, or after shutdown).
    pid_slot: Arc<Mutex<Option<u32>>>,
    /// How many times the child has been restarted after a crash.
    restarts: Arc<AtomicUsize>,
    /// Core -> Host notifications (one NDJSON line each) the supervision loop
    /// writes to the running child's stdin, in order. A line sent while no
    /// child is up waits for the next one.
    outbound_tx: mpsc::UnboundedSender<String>,
    /// `repositories/changed` notices (protocol 1.8), bounded: written only
    /// to a running generation that granted the plugin, otherwise dropped.
    notices_tx: mpsc::Sender<RepositoryNotice>,
}

/// How many `repositories/changed` notices wait for the supervision loop at
/// most; one past them is dropped (notices are not durable).
pub const REPOSITORY_NOTICE_QUEUE: usize = 1024;

/// One `repositories/changed` notice on its way to the host: the line, and
/// whom it is for (checked against the running generation's grants).
#[derive(Debug)]
struct RepositoryNotice {
    tenant: String,
    plugin: String,
    line: String,
}

impl PluginHostSupervisor {
    /// Spawn + supervise a host subprocess **only if** `experimental.plugins` is
    /// on. Returns `None` when the gate is off (no child, routes stay `404`).
    pub fn spawn_if_enabled(config: PluginHostConfig) -> Option<Self> {
        if !crate::plugin_frames::plugin_frames_enabled() {
            return None;
        }
        Some(Self::spawn(config))
    }

    /// Spawn + supervise a host subprocess unconditionally (the caller has already
    /// checked the gate). Prefer [`Self::spawn_if_enabled`].
    pub fn spawn(config: PluginHostConfig) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (reload_tx, reload_rx) = watch::channel(0u64);
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
        let (notices_tx, notices_rx) = mpsc::channel(REPOSITORY_NOTICE_QUEUE);
        let pid_slot = Arc::new(Mutex::new(None));
        let restarts = Arc::new(AtomicUsize::new(0));
        info!(
            plugins_dir = %config.plugins_dir.display(),
            "spawning experimental plugin-host subprocess"
        );
        let task = tokio::spawn(supervise(
            config,
            shutdown_rx,
            reload_rx,
            outbound_rx,
            notices_rx,
            pid_slot.clone(),
            restarts.clone(),
        ));
        Self {
            shutdown_tx,
            reload_tx,
            task: Mutex::new(Some(task)),
            pid_slot,
            restarts,
            outbound_tx,
            notices_tx,
        }
    }

    /// Pass a `repositories/changed` notice (protocol 1.8) to the running
    /// host for `tenant`, tagged with it. The supervision loop writes it only
    /// to a generation whose `hello` for that tenant granted the plugin
    /// `repositories.read` (the host checks the grant again before a worker
    /// sees it); with no generation running, or with
    /// [`REPOSITORY_NOTICE_QUEUE`] notices already waiting, it is dropped.
    pub fn send_repositories_changed(
        &self,
        tenant: &str,
        params: &ah_plugin_protocol::repositories::RepositoriesChangedParams,
    ) {
        let notice = RepositoryNotice {
            tenant: tenant.to_string(),
            plugin: params.plugin.clone(),
            line: crate::plugin_repositories::changed_line(tenant, params),
        };
        if let Err(err) = self.notices_tx.try_send(notice) {
            debug!(error = %err, "plugin-host: a repositories/changed notice was dropped");
        }
    }

    /// Tell the running host that a plugin's option values changed for one
    /// tenant (protocol 1.2 `plugin/options`): one line on its stdin, tagged
    /// with the tenant like every routed line. The host hands the values to
    /// that tenant's running workers of the plugin without restarting anything.
    pub fn send_plugin_options(&self, params: &PluginOptionsParams) {
        let line = serde_json::json!({
            "method": PLUGIN_OPTIONS_METHOD,
            "tenant": params.tenant,
            "params": params,
        });
        // The receiver lives as long as the supervision task; a send after
        // shutdown has nobody to tell.
        let _ = self.outbound_tx.send(line.to_string());
    }

    /// Reload the host (X8c): gracefully stop the current child and re-spawn it so
    /// `serve.ts` re-discovers the plugin set from `plugins_dir`. This is how a
    /// freshly-installed extra's plugin becomes LIVE (and a disabled one drops out)
    /// in the ALREADY-running host — not a restart-from-config a caller pre-seeded.
    ///
    /// Awaits until a fresh child process is observed up (a different PID than the
    /// one running when reload was requested), so the caller can then read the new
    /// plugin's frames off the live feed. Best-effort: returns after a bounded wait
    /// even if no new PID is observed (e.g. the supervisor is shutting down).
    pub async fn reload(&self) {
        let previous_pid = self.child_pid();
        // Bump the reload generation; the supervise loop selects on this.
        let next = self.reload_tx.borrow().wrapping_add(1);
        let _ = self.reload_tx.send(next);
        // Wait for a genuinely fresh child (different PID) to come up.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let pid = self.child_pid();
            if pid.is_some() && pid != previous_pid {
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// The PID of the currently running child, if one is up right now.
    pub fn child_pid(&self) -> Option<u32> {
        *self.pid_slot.lock().unwrap()
    }

    /// How many times the child was restarted after a crash (0 until the first).
    pub fn restart_count(&self) -> usize {
        self.restarts.load(Ordering::SeqCst)
    }

    /// Cleanly stop the supervisor and terminate the child, awaiting the
    /// supervision task so no orphan process is left behind. Idempotent.
    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        let handle = self.task.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }
}

impl Drop for PluginHostSupervisor {
    fn drop(&mut self) {
        // Signal shutdown; the child is spawned with `kill_on_drop(true)` so an
        // aborted task still reaps its direct child (the `tsx` launcher).
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.task.lock().unwrap().take() {
            handle.abort();
        }
        // `kill_on_drop` only reaps the direct child; the launcher's grandchild
        // `node` host lives in the child's process group. Reap the whole group so
        // even a panic-driven teardown (aborted task) leaves no orphan behind.
        #[cfg(unix)]
        if let Some(pid) = *self.pid_slot.lock().unwrap() {
            // SAFETY: the child was spawned as its own group leader.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
}

/// A Plugin Protocol envelope streamed from the host on the child's stdout.
///
/// X9b-2 adds the **tenancy routing** the host tags each frame with: `scope`
/// (`"shared"` | `"tenant"`), the producing `tenant` (tenant tier), and — for a
/// shared-tier frame — the `tenants` it must fan to (every tenant the plugin is
/// enabled for). Absent tags mean the single-tenant default: [`DEFAULT_TENANT`].
#[derive(Debug, Deserialize)]
struct ProtocolEnvelope {
    method: String,
    #[serde(default)]
    params: serde_json::Value,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    tenant: Option<String>,
    #[serde(default)]
    tenants: Vec<String>,
}

impl ProtocolEnvelope {
    /// The tenants a frame carried by this envelope must be delivered to: the
    /// explicit `tenants` list for a shared-tier frame, else the single producing
    /// `tenant`, else the single-tenant [`DEFAULT_TENANT`].
    fn targets(&self) -> Vec<String> {
        if self.scope.as_deref() == Some("shared") {
            self.tenants.clone()
        } else {
            vec![
                self.tenant
                    .clone()
                    .unwrap_or_else(|| crate::plugin_frames::DEFAULT_TENANT.to_string()),
            ]
        }
    }
}

/// Credentials the plugin host does not inherit beyond the server-secret rule:
/// the generic GitHub token names (`gh` and Actions conventions).
pub const PLUGIN_HOST_REMOVED_ENV_VARS: &[&str] = &["GH_TOKEN", "GITHUB_TOKEN"];

/// Build the host launch command (piped stdio, killed with the parent).
fn build_command(config: &PluginHostConfig) -> Command {
    let mut cmd = host_launcher_command(config);
    // Plugin code runs in this process tree. No plugin reads a server credential
    // from its environment, so none is passed.
    ah_core::server_secrets::scrub_tokio(&mut cmd);
    // Nor a GitHub token the operator's shell holds: the server rule passes
    // these generic names on to agents, but a plugin reaches GitHub only
    // through the core's provider, which holds the server's own token
    // (protocol 1.6, `crate::plugin_core_services`).
    for name in PLUGIN_HOST_REMOVED_ENV_VARS {
        cmd.env_remove(name);
    }
    // Which core providers exist (ids and interfaces, never a credential).
    match crate::plugin_core_services::host_env_value() {
        Some(value) => cmd.env(crate::plugin_core_services::CORE_PROVIDERS_ENV, value),
        None => cmd.env_remove(crate::plugin_core_services::CORE_PROVIDERS_ENV),
    };
    cmd.env("AH_PLUGIN_HOST_PLUGINS_DIR", &config.plugins_dir)
        // The child host must also see the gate as on (its own routes/relays gate
        // on it). The server only spawns a child when the gate is on, so this is
        // always consistent.
        .env("AH_EXPERIMENTAL_PLUGINS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Pipe (do NOT inherit) stderr: an inherited fd would keep the parent's
        // stderr open past the child's lifetime. We drain it to tracing instead.
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if config.commercial {
        cmd.env("AH_PLUGIN_COMMERCIAL", "1");
    }
    // Run the child as its OWN process-group leader so we can reap the whole
    // tree, not just the direct child. The `tsx` launcher spawns a grandchild
    // `node` that runs the real host + its worker threads; if we only ever kill
    // the launcher PID, a crash (or even a clean stop) orphans that grandchild.
    // Grouping lets `kill(-pgid, …)` terminate the launcher AND its node child.
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

/// The launcher invocation for the `tsx` serve entry (`tsx <serve_entry>`),
/// resolved per platform.
///
/// On unix `config.tsx_bin` (the `node_modules/.bin/tsx` shim) is executed
/// directly. On Windows that shim is `tsx.cmd`, which Rust's `Command` can
/// neither PATHEXT-resolve from the extension-less path nor exec with args
/// (post-CVE-2024-24576). We instead run `node` against tsx's own JS entry
/// (`node_modules/tsx/dist/cli.mjs`) — exactly what the shim itself does, with
/// no shell. Mirrors the webui-e2e Windows fix (024ffa6fa).
#[cfg(not(windows))]
fn host_launcher_command(config: &PluginHostConfig) -> Command {
    let mut cmd = Command::new(&config.tsx_bin);
    cmd.arg(&config.serve_entry);
    cmd
}

#[cfg(windows)]
fn host_launcher_command(config: &PluginHostConfig) -> Command {
    // `config.tsx_bin` is canonically `<root>/node_modules/.bin/tsx`; tsx's JS
    // entry sits at `<root>/node_modules/tsx/dist/cli.mjs`. Derive it from the
    // shim's `node_modules` dir; fall back to the shim path if the layout is
    // unexpected (preserving the prior behavior).
    let tsx_cli = config
        .tsx_bin
        .parent() // .../node_modules/.bin
        .and_then(|bin| bin.parent()) // .../node_modules
        .map(|node_modules| node_modules.join("tsx").join("dist").join("cli.mjs"))
        .filter(|cli| cli.exists());
    match tsx_cli {
        Some(cli) => {
            let mut cmd = Command::new("node");
            cmd.arg(cli).arg(&config.serve_entry);
            cmd
        }
        None => {
            let mut cmd = Command::new(&config.tsx_bin);
            cmd.arg(&config.serve_entry);
            cmd
        }
    }
}

/// Why the inner (per-child) supervision loop broke out.
enum Outcome {
    /// The child exited on its own (a crash): restart with backoff.
    Crashed,
    /// A clean server shutdown was signaled: terminate the child and stop.
    Shutdown,
    /// A reload (X8c install/disable) was requested: terminate the child and
    /// re-spawn immediately so the host re-discovers the plugin set.
    Reload,
}

/// The supervision loop: (re)spawn the child, pump its output into the hub, route
/// events back, and restart on crash with backoff until a shutdown is signaled.
async fn supervise(
    config: PluginHostConfig,
    mut shutdown_rx: watch::Receiver<bool>,
    mut reload_rx: watch::Receiver<u64>,
    mut outbound_rx: mpsc::UnboundedReceiver<String>,
    mut notices_rx: mpsc::Receiver<RepositoryNotice>,
    pid_slot: Arc<Mutex<Option<u32>>>,
    restarts: Arc<AtomicUsize>,
) {
    let mut attempt: usize = 0;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let mut child = match build_command(&config).spawn() {
            Ok(child) => child,
            Err(err) => {
                // Name the runner: a missing one (the JavaScript
                // dependencies not installed) is the usual cause.
                warn!(
                    error = %err,
                    tsx_bin = %config.tsx_bin.display(),
                    serve_entry = %config.serve_entry.display(),
                    "plugin-host: failed to spawn child; backing off"
                );
                attempt += 1;
                restarts.store(attempt, Ordering::SeqCst);
                if wait_backoff(&mut shutdown_rx, backoff(attempt, &config)).await {
                    break;
                }
                continue;
            }
        };

        // Notices that arrived while no generation ran had no worker to reach:
        // dropped, not replayed (protocol 1.8; plugins read again on start).
        while notices_rx.try_recv().is_ok() {}
        let child_pid = child.id();
        if let Some(pid) = child_pid {
            *pid_slot.lock().unwrap() = Some(pid);
            debug!(pid, "plugin-host: child up");
        }
        let stdout = child.stdout.take().expect("child stdout is piped");
        let mut stdin = child.stdin.take().expect("child stdin is piped");
        // The pump says when this generation's first `hello` arrives: the
        // handshake after which it is told the boxes (PF-AREQ3).
        let (handshake_tx, mut handshake_rx) = oneshot::channel();
        // Whether the handshake signal is still to come (the arm below polls
        // it once), and whether this generation said `hello` (only then are
        // boxes forwarded).
        let mut handshake_pending = true;
        let mut handshaken = false;
        // This generation's answers to its own requests (`sessions/result`),
        // written to its stdin; a generation's answers never reach the next.
        let (reply_tx, mut reply_rx) = mpsc::unbounded_channel::<String>();
        // The `repositories.read` grants of this generation's `hello`s, which
        // its pump records and the notices below are checked against.
        let repositories_grants = Arc::new(Mutex::new(RepositoriesGrants::default()));
        let pump = tokio::spawn(pump_stdout_with_replies(
            stdout,
            config.commercial,
            Some(handshake_tx),
            Some(reply_tx),
            Arc::clone(&repositories_grants),
        ));
        // Drain the child's stderr to tracing so a piped fd never fills / blocks
        // and host diagnostics are visible.
        let stderr_drain = child.stderr.take().map(|stderr| {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    debug!(target: "plugin_host", "{line}");
                }
            })
        });

        // Interleave: wait for the child, watch for shutdown, and forward buffered
        // browser events to the child's stdin.
        let mut ev_interval = tokio::time::interval(Duration::from_millis(50));
        ev_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let outcome = loop {
            tokio::select! {
                status = child.wait() => {
                    debug!(?status, "plugin-host: child exited");
                    break Outcome::Crashed;
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break Outcome::Shutdown;
                    }
                }
                Some(line) = outbound_rx.recv() => {
                    // A core notification (`plugin/options`): one NDJSON line.
                    let mut bytes = line;
                    bytes.push('\n');
                    if stdin.write_all(bytes.as_bytes()).await.is_ok() {
                        let _ = stdin.flush().await;
                    }
                    // On a write error the child is gone; `wait()` fires next.
                }
                Some(notice) = notices_rx.recv() => {
                    // Protocol 1.8: only to a generation that granted the
                    // plugin `repositories.read` for the tenant.
                    let granted = repositories_grants
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .allows(&notice.tenant, &notice.plugin);
                    if granted {
                        let _ = write_line(&mut stdin, notice.line).await;
                    } else {
                        debug!(plugin = %notice.plugin, tenant = %notice.tenant, "plugin-host: repositories/changed for a plugin this generation did not grant; dropped");
                    }
                }
                Some(line) = reply_rx.recv() => {
                    // An answer to one of this child's requests: one NDJSON
                    // line. On a write error the child is gone; `wait()`
                    // fires next.
                    let _ = write_line(&mut stdin, line).await;
                }
                handshake = &mut handshake_rx, if handshake_pending => {
                    handshake_pending = false;
                    // The pump ending without a `hello` (the sender dropped)
                    // means the child's stdout closed: it is told no box, now
                    // or later, as it never said `hello`.
                    if handshake.is_ok() {
                        handshaken = true;
                        // A box reported while no generation had said `hello`
                        // is among the kept boxes, so the buffer is dropped
                        // (drained first, so a report racing this replay is
                        // forwarded again rather than lost), then the last box
                        // of every contribution is replayed.
                        let _ = plugin_frame_hub().drain_resizes();
                        let boxes = plugin_frame_hub().last_boxes();
                        if !boxes.is_empty() {
                            debug!(count = boxes.len(), "plugin-host: replaying TUI boxes after hello");
                        }
                        for rz in &boxes {
                            if write_line(&mut stdin, resize_line(rz)).await.is_err() {
                                break;
                            }
                        }
                        // Protocol 1.4: likewise every viewer's open widget,
                        // so the plugins know their viewers after a restart.
                        let _ = plugin_frame_hub().drain_viewer_lines();
                        for open in plugin_frame_hub().kept_opens() {
                            if write_line(&mut stdin, open_line(&open)).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                changed = reload_rx.changed() => {
                    // X8c: an install/disable bumped the reload generation. Cleanly
                    // stop this child and re-spawn so `serve.ts` re-discovers the
                    // (now-changed) plugin set from `plugins_dir`.
                    if changed.is_ok() {
                        debug!("plugin-host: reload requested");
                        break Outcome::Reload;
                    }
                }
                _ = ev_interval.tick() => {
                    let mut child_gone = false;
                    for ev in plugin_frame_hub().drain_events() {
                        let line = serde_json::json!({
                            "method": "contribution/event",
                            // X9b-2: tag the event with its tenant so the host routes
                            // it to that tenant's live consumer worker.
                            "tenant": ev.tenant,
                            "params": {
                                "contributionId": ev.contribution_id,
                                "surface": ev.surface.clone().unwrap_or_else(|| "web".to_string()),
                                "event": {
                                    "type": ev.kind.clone().unwrap_or_else(|| "action".to_string()),
                                    "name": ev.name,
                                    "value": ev.value,
                                    "itemId": ev.item_id,
                                    "actionId": ev.action_id,
                                },
                            },
                        });
                        let mut bytes = line.to_string();
                        bytes.push('\n');
                        if stdin.write_all(bytes.as_bytes()).await.is_err() {
                            // The child is gone; the wait() branch will fire next.
                            child_gone = true;
                            break;
                        }
                        let _ = stdin.flush().await;
                    }
                    // Forward buffered, tenant-resolved forge webhook deliveries (F3)
                    // to the host so the subscribed provider consumes them. Each is
                    // tagged with the SINGLE tenant its signing secret resolved to, so
                    // the host routes it only to that tenant's provider subscription.
                    if !child_gone {
                        for wh in plugin_frame_hub().drain_webhooks() {
                            let line = serde_json::json!({
                                "method": "webhook/deliver",
                                "tenant": wh.tenant,
                                "params": {
                                    "plugin": wh.plugin,
                                    "event": wh.event,
                                    "payload": wh.payload,
                                },
                            });
                            let mut bytes = line.to_string();
                            bytes.push('\n');
                            if stdin.write_all(bytes.as_bytes()).await.is_err() {
                                child_gone = true;
                                break;
                            }
                            let _ = stdin.flush().await;
                        }
                    }
                    // Forward buffered `contribution/resize`s from the ah-tui dashboard
                    // (X8b) to the host so the plugin can re-render to the new box,
                    // once this generation has said `hello` (until then they wait
                    // in the buffer, and the handshake replays the kept boxes).
                    if !child_gone && handshaken {
                        for rz in plugin_frame_hub().drain_resizes() {
                            if write_line(&mut stdin, resize_line(&rz)).await.is_err() {
                                child_gone = true;
                                break;
                            }
                        }
                    }
                    // Forward the viewers' opens and closes of status row
                    // widgets (protocol 1.4) the same way, in order.
                    if !child_gone && handshaken {
                        for line in plugin_frame_hub().drain_viewer_lines() {
                            let text = match &line {
                                ViewerLine::Open(open) => open_line(open),
                                ViewerLine::Close(close) => close_line(close),
                            };
                            if write_line(&mut stdin, text).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        };

        pump.abort();
        if let Some(drain) = stderr_drain {
            drain.abort();
        }
        *pid_slot.lock().unwrap() = None;
        // The host's plugins are unhealthy until a new generation says
        // `hello`: their status row widgets take no space meanwhile.
        plugin_frame_hub().push_host_down();

        match outcome {
            Outcome::Shutdown => {
                // Clean shutdown: terminate the child gracefully, then force-kill.
                terminate_child(&mut child).await;
                break;
            }
            Outcome::Reload => {
                // Intentional reload (X8c): terminate the current child gracefully,
                // then loop straight back to re-spawn a fresh host WITHOUT the crash
                // backoff or restart counter — this is not a failure.
                terminate_child(&mut child).await;
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            Outcome::Crashed => {}
        }

        // Crash path: `child.wait()` already reaped the group LEADER (the `tsx`
        // launcher), but its grandchild `node` host — orphaned into init when the
        // leader died uncatchably (e.g. SIGKILL) — is still alive in the leader's
        // process group. Reap the whole group so a crash never leaks the host.
        #[cfg(unix)]
        if let Some(pid) = child_pid {
            // SAFETY: signalling a process group we created (the child was spawned
            // as its own group leader) is a well-defined syscall.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }

        if *shutdown_rx.borrow() {
            break;
        }
        attempt += 1;
        restarts.store(attempt, Ordering::SeqCst);
        warn!(
            attempt,
            "plugin-host: child crashed; restarting with backoff"
        );
        if wait_backoff(&mut shutdown_rx, backoff(attempt, &config)).await {
            break;
        }
    }
    *pid_slot.lock().unwrap() = None;
    debug!("plugin-host: supervisor exiting");
}

/// The `contribution/resize` line the host reads for a box the dashboard
/// reported: `{contributionId, surface, box: {w, h}}` as the protocol has it,
/// tagged with the box's tenant like every routed line (`null` when none was
/// named: the host then routes to any live consumer for the plugin).
fn resize_line(rz: &ContributionResizeRecord) -> String {
    serde_json::json!({
        "method": "contribution/resize",
        "tenant": rz.tenant,
        "params": {
            "contributionId": rz.contribution_id,
            "surface": rz.surface.clone().unwrap_or_else(|| "tui".to_string()),
            "box": { "w": rz.box_w, "h": rz.box_h },
        },
    })
    .to_string()
}

/// The `contribution/open` line the host reads for a viewer that shows a
/// status row widget (protocol 1.4): the protocol's params with the one-row
/// box, tagged with the viewer's tenant.
fn open_line(open: &ViewerOpenRecord) -> String {
    serde_json::json!({
        "method": "contribution/open",
        "tenant": open.tenant,
        "params": {
            "contributionId": open.contribution_id,
            "surface": "tui",
            "viewer": open.viewer,
            "box": { "w": open.box_w, "h": 1 },
            "session": open.session,
            "view": open.view,
        },
    })
    .to_string()
}

/// The `contribution/close` line the host reads for a viewer that stopped
/// showing a status row widget (protocol 1.4), tagged with its tenant.
fn close_line(close: &ViewerCloseRecord) -> String {
    serde_json::json!({
        "method": "contribution/close",
        "tenant": close.tenant,
        "params": {
            "contributionId": close.contribution_id,
            "viewer": close.viewer,
        },
    })
    .to_string()
}

/// Write one NDJSON line to the child's stdin and flush it.
async fn write_line<W>(stdin: &mut W, line: String) -> std::io::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut bytes = line;
    bytes.push('\n');
    stdin.write_all(bytes.as_bytes()).await?;
    stdin.flush().await
}

/// Read the child's stdout line-by-line and push each Plugin Protocol message
/// into the shared hub. Non-JSON / unknown lines are tolerated (the child's
/// stdout is the protocol channel, but the reader never chokes on stray output).
/// `handshake`, when given, is signalled at the first `hello` (the supervisor
/// then tells the child the kept TUI boxes); it is dropped unsignalled when the
/// stream ends without one. (The supervisor itself runs
/// [`pump_stdout_with_replies`]; this is that pump answering no request.)
#[cfg(test)]
async fn pump_stdout<R>(stdout: R, commercial: bool, handshake: Option<oneshot::Sender<()>>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    pump_stdout_with_replies(stdout, commercial, handshake, None, Default::default()).await;
}

/// Answer one host request off the stdout loop: its own task, which waits for
/// one of `permits` (so a plugin asking in a loop queues instead of fanning
/// out reads) and sends the line `answer` makes on `replies`.
fn answer_off_loop<F>(
    replies: &mpsc::UnboundedSender<String>,
    permits: &Arc<tokio::sync::Semaphore>,
    answer: F,
) where
    F: std::future::Future<Output = String> + Send + 'static,
{
    let (replies, permits) = (replies.clone(), Arc::clone(permits));
    tokio::spawn(async move {
        // Never closed: this waits for a permit.
        let _permit = permits.acquire_owned().await;
        let _ = replies.send(answer.await);
    });
}

/// Read the child's stdout as `pump_stdout` does, and also answer the host's
/// requests: a `sessions/query` line (protocol 1.3) is decided against the
/// `sessions.read` grants this generation's `hello` lines declared
/// ([`SessionsGrants`]) and its
/// `sessions/result` line is sent on `replies`, which the supervisor writes to
/// the child's stdin. The read runs in its own task, so a slow store never
/// holds back the frames behind it. Without `replies` a query is not answered.
/// A `service/invoke` line to a core provider (protocol 1.6) is decided against
/// the `consumes` of this generation's `hello` lines ([`CoreServiceGrants`]) and
/// answered the same way, from its own task, and so is a `repositories/query`
/// line (protocol 1.7, the `repositories.read` capability) against the
/// `repositories.read` grants ([`RepositoriesGrants`]), answered from the
/// repository state fetcher's model of the tenant's organization
/// ([`crate::plugin_repositories`]), and a `repositories/compare` line
/// (protocol 1.8) the same way. The `repositories.read` grants are recorded
/// in `repositories_grants`, which the supervisor also checks a
/// `repositories/changed` notice against.
async fn pump_stdout_with_replies<R>(
    stdout: R,
    commercial: bool,
    mut handshake: Option<oneshot::Sender<()>>,
    replies: Option<mpsc::UnboundedSender<String>>,
    repositories_grants: Arc<Mutex<RepositoriesGrants>>,
) where
    R: tokio::io::AsyncRead + Unpin,
{
    use std::collections::HashMap;

    let mut lines = BufReader::new(stdout).lines();
    // The host owns inbox ordering/attribution; we hold ONE model PER TENANT here
    // (X9b-2) and re-broadcast that tenant's ordered snapshot as its items stream
    // in — so tenant A's inbox is a distinct model from tenant B's, and a shared
    // item is applied to every enabled tenant's model. These live per-child, so a
    // reload (enable/disable) rebuilds them: a disabled plugin's items are gone.
    let mut inbox: HashMap<String, InboxModel> = HashMap::new();
    let mut activity: HashMap<String, Vec<(String, ActivityItem)>> = HashMap::new();
    // The plugins each tenant's `hello` granted `sessions.read` (protocol 1.3).
    let mut sessions_grants = SessionsGrants::default();
    // The consumers each tenant's `hello` declared (protocol 1.6 core providers).
    let mut core_grants = CoreServiceGrants::default();
    let core_calls = std::sync::Arc::new(tokio::sync::Semaphore::new(
        crate::plugin_core_services::MAX_CONCURRENT_CORE_CALLS,
    ));
    // At most this many session reads run at once for one host generation; a
    // plugin that asks in a loop queues behind them instead of fanning out
    // store reads.
    let session_reads = std::sync::Arc::new(tokio::sync::Semaphore::new(
        crate::plugin_sessions::MAX_CONCURRENT_SESSION_READS,
    ));
    // Likewise for repository reads, which may run Git in a mirror.
    let repository_reads = std::sync::Arc::new(tokio::sync::Semaphore::new(
        crate::plugin_repositories::MAX_CONCURRENT_REPOSITORY_READS,
    ));
    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) | Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let envelope: ProtocolEnvelope = match serde_json::from_str(trimmed) {
            Ok(env) => env,
            Err(_) => continue,
        };
        let targets = envelope.targets();
        match envelope.method.as_str() {
            "panel/web/frame" => {
                if let Ok(params) = serde_json::from_value::<PanelWebFrameParams>(envelope.params) {
                    plugin_frame_hub().push_web_frame(&targets, &params);
                }
            }
            "panel/tui/frame" => {
                if let Ok(params) = serde_json::from_value::<PanelTuiFrameParams>(envelope.params) {
                    plugin_frame_hub().push_tui_frame(&targets, &params);
                }
            }
            "slot/frame" => {
                if let Ok(params) = serde_json::from_value::<SlotFrameParams>(envelope.params) {
                    plugin_frame_hub().push_slot_frame(&targets, &params);
                }
            }
            // Protocol 1.1: the host's handshake names each enabled plugin's
            // manifest, so the session viewer learns the status row widgets
            // they declare; then their typed widget content.
            "hello" => {
                if let Ok(params) = serde_json::from_value::<HelloParams>(envelope.params) {
                    // The generation's handshake: the supervisor may now tell
                    // it the boxes (one signal, at its first `hello`).
                    if let Some(tx) = handshake.take() {
                        let _ = tx.send(());
                    }
                    for tenant in &targets {
                        sessions_grants.record_hello(tenant, &params);
                        repositories_grants
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .record_hello(tenant, &params);
                        core_grants.record_hello(tenant, &params);
                    }
                    let plugins = params
                        .plugins
                        .iter()
                        .map(|manifest| HostPlugin {
                            id: manifest.id.clone(),
                            status_bar_widgets: declared_status_bar_widgets(manifest),
                            panel_titles: declared_panel_titles(manifest),
                        })
                        .collect();
                    plugin_frame_hub().push_host_up(&targets, plugins);
                }
            }
            // Protocol 1.3: a plugin asks for its tenant's sessions.
            ah_plugin_protocol::messages::SESSIONS_QUERY_METHOD => {
                let Some(replies) = replies.as_ref() else {
                    continue;
                };
                match crate::plugin_sessions::decide(
                    envelope.scope.as_deref(),
                    envelope.tenant.as_deref(),
                    &envelope.params,
                    &sessions_grants,
                ) {
                    SessionsDecision::Drop => {}
                    SessionsDecision::Refuse { tenant, result } => {
                        debug!(plugin = %result.plugin, "plugin-host: sessions/query refused");
                        let _ = replies.send(crate::plugin_sessions::result_line(
                            tenant.as_deref(),
                            &result,
                        ));
                    }
                    SessionsDecision::Read { tenant, org, query } => {
                        let replies = replies.clone();
                        let session_reads = session_reads.clone();
                        tokio::spawn(async move {
                            // The semaphore is never closed, so this waits
                            // for a permit rather than failing.
                            let _permit = session_reads.acquire_owned().await;
                            let result = crate::plugin_sessions::answer(
                                crate::plugin_sessions::current_plugin_sessions_source(),
                                &org,
                                &query,
                            )
                            .await;
                            let _ = replies
                                .send(crate::plugin_sessions::result_line(Some(&tenant), &result));
                        });
                    }
                }
            }
            // Protocol 1.7: a plugin asks about one of its tenant's repositories.
            ah_plugin_protocol::repositories::REPOSITORIES_QUERY_METHOD => {
                let Some(replies) = replies.as_ref() else {
                    continue;
                };
                let decision = crate::plugin_repositories::decide(
                    envelope.scope.as_deref(),
                    envelope.tenant.as_deref(),
                    &envelope.params,
                    &repositories_grants.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
                );
                match decision {
                    RepositoriesDecision::Drop => {}
                    RepositoriesDecision::Refuse { tenant, result } => {
                        debug!(plugin = %result.plugin, "plugin-host: repositories/query refused");
                        let _ = replies.send(crate::plugin_repositories::result_line(
                            tenant.as_deref(),
                            &result,
                        ));
                    }
                    RepositoriesDecision::Read {
                        tenant,
                        org,
                        canonical,
                        query,
                    } => answer_off_loop(replies, &repository_reads, async move {
                        let result = crate::plugin_repositories::answer(
                            crate::plugin_repositories::current_plugin_repositories_fetcher(),
                            &org,
                            &canonical,
                            &query,
                        )
                        .await;
                        crate::plugin_repositories::result_line(Some(&tenant), &result)
                    }),
                }
            }
            // Protocol 1.8: a plugin compares a base with many heads.
            ah_plugin_protocol::repositories::REPOSITORIES_COMPARE_METHOD => {
                let Some(replies) = replies.as_ref() else {
                    continue;
                };
                let decision = crate::plugin_repositories::decide_compare(
                    envelope.scope.as_deref(),
                    envelope.tenant.as_deref(),
                    &envelope.params,
                    &repositories_grants.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
                );
                match decision {
                    CompareDecision::Drop => {}
                    CompareDecision::Refuse { tenant, result } => {
                        debug!(plugin = %result.plugin, "plugin-host: repositories/compare refused");
                        let _ = replies.send(crate::plugin_repositories::compare_result_line(
                            tenant.as_deref(),
                            &result,
                        ));
                    }
                    CompareDecision::Compare {
                        tenant,
                        org,
                        canonical,
                        request,
                    } => answer_off_loop(replies, &repository_reads, async move {
                        let result = crate::plugin_repositories::answer_compare(
                            crate::plugin_repositories::current_plugin_repositories_fetcher(),
                            &org,
                            &canonical,
                            &request,
                        )
                        .await;
                        crate::plugin_repositories::compare_result_line(Some(&tenant), &result)
                    }),
                }
            }
            // Protocol 1.7: a plugin registers interest in a repository its
            // options name.
            ah_plugin_protocol::repositories::REPOSITORIES_REGISTER_METHOD => {
                let Some(replies) = replies.as_ref() else {
                    continue;
                };
                let decision = crate::plugin_repositories::decide_register(
                    envelope.scope.as_deref(),
                    envelope.tenant.as_deref(),
                    &envelope.params,
                    &repositories_grants.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
                );
                match decision {
                    crate::plugin_repositories::RegisterDecision::Drop => {}
                    crate::plugin_repositories::RegisterDecision::Refuse { tenant, result } => {
                        debug!(plugin = %result.plugin, "plugin-host: repositories/register refused");
                        let _ = replies.send(crate::plugin_repositories::register_result_line(
                            tenant.as_deref(),
                            &result,
                        ));
                    }
                    crate::plugin_repositories::RegisterDecision::Register {
                        tenant,
                        org,
                        canonical,
                        request,
                        decls,
                    } => answer_off_loop(replies, &repository_reads, async move {
                        let result = crate::plugin_repositories::register(
                            crate::plugin_repositories::current_plugin_repositories_service(),
                            &tenant,
                            &org,
                            &canonical,
                            &request,
                            &decls,
                        )
                        .await;
                        crate::plugin_repositories::register_result_line(Some(&tenant), &result)
                    }),
                }
            }
            // Protocol 1.6: a consumer calls a core provider (`core:github`).
            ah_plugin_protocol::services::SERVICE_INVOKE_METHOD => {
                let Some(replies) = replies.as_ref() else {
                    continue;
                };
                match crate::plugin_core_services::decide(
                    envelope.scope.as_deref(),
                    envelope.tenant.as_deref(),
                    &envelope.params,
                    &core_grants,
                ) {
                    CoreServiceDecision::Drop => {}
                    CoreServiceDecision::Refuse { tenant, result } => {
                        debug!(plugin = ?result.plugin, code = ?result.code, "plugin-host: service/invoke refused");
                        let _ = replies.send(crate::plugin_core_services::result_line(
                            tenant.as_deref(),
                            &result,
                        ));
                    }
                    CoreServiceDecision::Invoke {
                        tenant,
                        provider,
                        params,
                    } => {
                        let replies = replies.clone();
                        let core_calls = core_calls.clone();
                        tokio::spawn(async move {
                            // Never closed: this waits for a permit.
                            let _permit = core_calls.acquire_owned().await;
                            let result =
                                crate::plugin_core_services::answer(&provider, &params).await;
                            let _ = replies.send(crate::plugin_core_services::result_line(
                                Some(&tenant),
                                &result,
                            ));
                        });
                    }
                }
            }
            // Protocol 1.5: a plugin asks the intents layer to run an intent,
            // with its Extension as the origin (`crate::plugin_intents`).
            ah_plugin_protocol::messages::INTENT_RUN_METHOD => {
                let Some(replies) = replies.as_ref() else {
                    continue;
                };
                // The tenant's grants are read from the database, so the
                // answer is decided off this loop.
                let replies = replies.clone();
                let (scope, tenant, params) = (
                    envelope.scope.clone(),
                    envelope.tenant.clone(),
                    envelope.params,
                );
                tokio::spawn(async move {
                    match crate::plugin_intent_grants::decide_with_grants(
                        crate::plugin_tenancy::current_plugin_db(),
                        scope.as_deref(),
                        tenant.as_deref(),
                        &params,
                    )
                    .await
                    {
                        crate::plugin_intents::IntentLine::Answer { tenant, result } => {
                            let _ = replies.send(crate::plugin_intents::result_line(
                                tenant.as_deref(),
                                &result,
                            ));
                        }
                        crate::plugin_intents::IntentLine::Deliver {
                            tenant,
                            viewer,
                            intent,
                            result,
                        } => {
                            let answer = crate::plugin_intents::answer_viewed(
                                &tenant, &viewer, &intent, *result,
                            );
                            let _ = replies
                                .send(crate::plugin_intents::result_line(Some(&tenant), &answer));
                        }
                        crate::plugin_intents::IntentLine::DeliverSession {
                            tenant,
                            session_id,
                            intent,
                            result,
                        } => {
                            let answer = crate::plugin_intents::answer_session(
                                &tenant,
                                &session_id,
                                &intent,
                                *result,
                            )
                            .await;
                            let _ = replies
                                .send(crate::plugin_intents::result_line(Some(&tenant), &answer));
                        }
                        crate::plugin_intents::IntentLine::SwitchAccount {
                            tenant,
                            session_id,
                            account,
                            result,
                        } => {
                            let answer = crate::plugin_intents::answer_switch(
                                &tenant,
                                &session_id,
                                account,
                                *result,
                            )
                            .await;
                            let _ = replies
                                .send(crate::plugin_intents::result_line(Some(&tenant), &answer));
                        }
                        crate::plugin_intents::IntentLine::Drop => {}
                    }
                });
            }
            "slot/upsert" => {
                if let Ok(params) = serde_json::from_value::<SlotUpsertParams>(envelope.params) {
                    plugin_frame_hub().push_slot_upsert(&targets, &params);
                }
            }
            "inbox/upsert" => {
                if let Ok(params) = serde_json::from_value::<InboxUpsertParams>(envelope.params) {
                    for tenant in &targets {
                        let model = inbox.entry(tenant.clone()).or_default();
                        model.upsert(&params.contribution_id, params.item.clone());
                        plugin_frame_hub().push_inbox(tenant, model);
                    }
                }
            }
            "inbox/retract" => {
                if let Ok(params) = serde_json::from_value::<InboxRetractParams>(envelope.params) {
                    for tenant in &targets {
                        let model = inbox.entry(tenant.clone()).or_default();
                        model.retract(&params.contribution_id, &params.item_id);
                        plugin_frame_hub().push_inbox(tenant, model);
                    }
                }
            }
            "activity/item" if commercial => {
                if let Ok(params) = serde_json::from_value::<ActivityItemParams>(envelope.params) {
                    for tenant in &targets {
                        let items = activity.entry(tenant.clone()).or_default();
                        items.push((params.contribution_id.clone(), params.item.clone()));
                        let snapshot = items.clone();
                        if let Some(feed) = build_activity_feed(
                            DeploymentTier::commercial(),
                            &ActivityLimits::default(),
                            || snapshot,
                        ) {
                            plugin_frame_hub().push_activity(tenant, &feed);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Terminate the child gracefully (SIGTERM so `serve.ts` shuts its workers down),
/// then force-kill if it lingers — guaranteeing no orphan.
async fn terminate_child(child: &mut Child) {
    // Capture the PID before `wait()` clears it; the child is its own group leader
    // so `-pid` addresses the whole tree (`tsx` launcher + grandchild `node`).
    #[cfg(unix)]
    let pgid = child.id();
    #[cfg(unix)]
    if let Some(pid) = pgid {
        // SAFETY: sending SIGTERM to a process group we created is well-defined.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        }
    }
    match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
        Ok(_) => {}
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }
    // Force-reap any group member that ignored SIGTERM (e.g. a grandchild node
    // mid-shutdown) so no orphan survives the server. ESRCH when already gone.
    #[cfg(unix)]
    if let Some(pid) = pgid {
        // SAFETY: same self-created process group as above.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
}

/// Sleep for `dur`, or return early if shutdown is signaled. Returns whether a
/// shutdown was signaled during the wait.
async fn wait_backoff(rx: &mut watch::Receiver<bool>, dur: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(dur) => {}
        _ = rx.changed() => {}
    }
    *rx.borrow()
}

/// Exponential backoff for restart attempt `n` (1-based), capped at the ceiling.
fn backoff(n: usize, config: &PluginHostConfig) -> Duration {
    let shift = (n.saturating_sub(1)).min(16) as u32;
    let scaled = config.backoff_base.saturating_mul(2u32.saturating_pow(shift));
    scaled.min(config.backoff_max)
}

/// Resolve `plugins_dir` under a repo root (used by the server wiring + tests).
pub fn default_plugins_dir_under(root: &Path) -> PathBuf {
    root.join("js-libs/plugin-host/tests/fixtures/plugins-live-x5")
}

/// The running plugin host, registered once the server spawned it so the
/// Extension install routes and the per-tenant enablement routes can reload it.
/// Held as a `Weak`, so it never keeps the child alive past `serve()` teardown.
static HOST_SUPERVISOR: std::sync::RwLock<Option<std::sync::Weak<PluginHostSupervisor>>> =
    std::sync::RwLock::new(None);

/// Register the running plugin host.
pub fn register_host_supervisor(supervisor: &std::sync::Arc<PluginHostSupervisor>) {
    *HOST_SUPERVISOR.write().expect("host supervisor registry") =
        Some(std::sync::Arc::downgrade(supervisor));
}

/// The running plugin host, if one is registered and still alive.
pub(crate) fn current_supervisor() -> Option<std::sync::Arc<PluginHostSupervisor>> {
    HOST_SUPERVISOR.read().ok()?.as_ref()?.upgrade()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plugin code runs under the host. The launch inherits no server secret, and
    /// what it sets itself still arrives. A real process reports its environment;
    /// the launcher is a script standing where `tsx` stands.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn the_plugin_host_inherits_no_server_secret() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("tsx");
        let report = dir.path().join("env.txt");
        std::fs::write(&script, format!("#!/bin/sh\nenv > {}\n", report.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = PluginHostConfig {
            plugins_dir: dir.path().to_path_buf(),
            tsx_bin: script,
            serve_entry: dir.path().join("serve.ts"),
            commercial: false,
            backoff_base: Duration::from_millis(1),
            backoff_max: Duration::from_millis(1),
        };
        std::env::set_var("AH_JWT_SECRET", "SERVER-SECRET");
        std::env::set_var("AH_PLUGIN_WEBHOOK_SECRETS_GITHUB", "SERVER-SECRET");
        std::env::set_var("AH_PLAIN_MARKER", "kept");
        let status = build_command(&config).status().await;
        std::env::remove_var("AH_JWT_SECRET");
        std::env::remove_var("AH_PLUGIN_WEBHOOK_SECRETS_GITHUB");
        std::env::remove_var("AH_PLAIN_MARKER");
        assert!(status.unwrap().success());
        let seen = std::fs::read_to_string(&report).unwrap();
        assert!(
            seen.contains("AH_PLAIN_MARKER=kept"),
            "vacuity guard: {seen}"
        );
        assert!(seen.contains("AH_EXPERIMENTAL_PLUGINS=1"), "{seen}");
        assert!(!seen.contains("SERVER-SECRET"), "{seen}");
    }
    use ah_plugin_protocol::relay::{
        INBOX_STATE_EVENT, SLOT_FRAME_EVENT, TUI_FRAME_EVENT, WEB_FRAME_EVENT,
    };

    /// The stdout pump routes each NDJSON Plugin Protocol line to the matching hub
    /// push (X8a/X8b seam), tolerating blank + non-JSON lines. Asserted against the
    /// real SSE events that reach hub subscribers — a dedicated unit test for the
    /// routing that X8a/X8b previously only had end-to-end coverage for.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn pump_stdout_routes_protocol_lines_to_the_hub() {
        // Subscribe before pumping so this test exercises the live broadcast path;
        // late-join replay is covered independently by `plugin_frames` tests.
        // Untagged host lines route to the single-tenant default (`t1`).
        let t = crate::plugin_frames::DEFAULT_TENANT;
        let mut web = plugin_frame_hub().subscribe(t);
        let mut tui = plugin_frame_hub().subscribe_tui(t);
        let mut inbox = plugin_frame_hub().subscribe_inbox(t);

        // A realistic host stdout: blank + junk lines interleaved with real frames,
        // both a panel/tui/frame and a slot/frame on the TUI channel.
        let ndjson = concat!(
            "\n",
            "not json at all\n",
            r#"{"method":"panel/web/frame","params":{"contributionId":"x:panel","html":"<p>hi</p>","morph":"outer"}}"#,
            "\n",
            r#"{"method":"panel/tui/frame","params":{"contributionId":"x:panel","ansi":"\u001b[1mHi\u001b[0m"}}"#,
            "\n",
            r#"{"method":"slot/frame","params":{"contributionId":"x:badge","location":"status-bar","tui":"3 PRs","box":{"w":12,"h":1}}}"#,
            "\n",
            r#"{"method":"inbox/upsert","params":{"contributionId":"x:review","item":{"id":"i1","kind":"pr.review-requested","title":"Review me","urgency":"high","state":"pending","actions":[],"ts":1}}}"#,
            "\n",
        );

        // Runs to EOF over the in-memory reader (commercial off).
        pump_stdout(ndjson.as_bytes(), false, None).await;

        let web_ev = web.try_recv().expect("a web frame reached the hub");
        assert_eq!(web_ev.event, WEB_FRAME_EVENT);
        assert!(web_ev.data.contains("x:panel"));

        // The TUI channel carries BOTH the panel tui frame AND the slot frame.
        let first = tui.try_recv().expect("a tui frame reached the hub");
        let second = tui.try_recv().expect("a slot frame reached the hub");
        let names = [first.event.as_str(), second.event.as_str()];
        assert!(names.contains(&TUI_FRAME_EVENT), "tui panel frame routed");
        assert!(names.contains(&SLOT_FRAME_EVENT), "slot frame routed");

        let inbox_ev = inbox.try_recv().expect("an inbox snapshot reached the hub");
        assert_eq!(inbox_ev.event, INBOX_STATE_EVENT);
        assert!(inbox_ev.data.contains("Review me"));
    }

    /// PF-AREQ3: the forwarded box line has the protocol's
    /// `contribution/resize` params and the box's tenant as its routing tag.
    #[test]
    fn resize_line_carries_the_box_and_its_tenant() {
        let line = resize_line(&ContributionResizeRecord {
            contribution_id: "promotion-monitor:promotions".to_string(),
            surface: Some("tui".to_string()),
            box_w: 118,
            box_h: 6,
            tenant: Some("org-a".to_string()),
        });
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "method": "contribution/resize",
                "tenant": "org-a",
                "params": {
                    "contributionId": "promotion-monitor:promotions",
                    "surface": "tui",
                    "box": { "w": 118, "h": 6 },
                },
            })
        );
        // The params are the protocol's `contribution/resize` (the extra
        // `surface` is kept as an unknown field).
        let params: ah_plugin_protocol::messages::ContributionResizeParams =
            serde_json::from_value(v["params"].clone()).unwrap();
        assert_eq!(
            params.box_size,
            ah_plugin_protocol::messages::BoxSize::new(118, 6)
        );

        // No tenant named, no surface: `null` routes to any consumer, `tui`.
        let untagged = resize_line(&ContributionResizeRecord {
            contribution_id: "p:panel".to_string(),
            surface: None,
            box_w: 78,
            box_h: 6,
            tenant: None,
        });
        let v: serde_json::Value = serde_json::from_str(&untagged).unwrap();
        assert!(v["tenant"].is_null(), "{v}");
        assert_eq!(v["params"]["surface"], "tui");
    }

    /// The pump signals the handshake at the host's first `hello`, and drops
    /// the signal when the stream ends without one.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn pump_stdout_signals_the_handshake_at_hello_only() {
        let (tx, rx) = oneshot::channel();
        let no_hello = concat!(
            r#"{"method":"panel/tui/frame","params":{"contributionId":"hs:panel","ansi":"x"}}"#,
            "\n",
        );
        pump_stdout(no_hello.as_bytes(), false, Some(tx)).await;
        assert!(rx.await.is_err(), "no hello, no handshake");

        let (tx, rx) = oneshot::channel();
        let with_hello = concat!(
            r#"{"method":"panel/tui/frame","params":{"contributionId":"hs:panel","ansi":"x"}}"#,
            "\n",
            r#"{"method":"hello","scope":"tenant","tenant":"hs-tenant","params":{"protocol":"1.2","plugins":[]}}"#,
            "\n",
            r#"{"method":"hello","scope":"tenant","tenant":"hs-tenant-2","params":{"protocol":"1.2","plugins":[]}}"#,
            "\n",
        );
        pump_stdout(with_hello.as_bytes(), false, Some(tx)).await;
        assert!(rx.await.is_ok(), "the first hello is the handshake");
    }

    /// Protocol 1.1 on the stdout pump: the host's `hello` becomes the host
    /// state (up, each plugin's declared status row widgets and panel
    /// titles), a `slot/upsert`
    /// is relayed as is, both on the tenant's TUI channel and retained for a
    /// late viewer; when the host goes down the state says so with the same
    /// plugins, and the retained widget content is dropped.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn pump_stdout_relays_hello_and_slot_upserts_and_the_host_going_down() {
        use ah_plugin_protocol::relay::{HOST_STATE_EVENT, HostStatePayload, SLOT_UPSERT_EVENT};
        let tenant = "m9-status-widgets";
        let mut tui = plugin_frame_hub().subscribe_tui(tenant);
        let ndjson = concat!(
            r#"{"method":"hello","scope":"tenant","tenant":"m9-status-widgets","params":{"protocol":"1.1","plugins":[{"id":"ci-status","version":"0.1.0","contributes":{"panels":[{"id":"ci-detail","title":"CI"}],"slots":[{"id":"ci","location":"session-viewer.status-bar"},{"id":"badge","location":"task-card-badge"}]}}]}}"#,
            "
",
            r#"{"method":"slot/upsert","scope":"tenant","tenant":"m9-status-widgets","params":{"contributionId":"ci-status:ci","visible":true,"forms":[{"text":"CI ok"}]}}"#,
            "
",
        );
        pump_stdout(ndjson.as_bytes(), false, None).await;

        let state = tui.try_recv().expect("the host state reached the hub");
        assert_eq!(state.event, HOST_STATE_EVENT);
        let payload: HostStatePayload = serde_json::from_str(&state.data).unwrap();
        assert!(payload.up);
        assert_eq!(payload.plugins[0].id, "ci-status");
        assert_eq!(payload.plugins[0].status_bar_widgets, ["ci"]);
        assert_eq!(
            payload.plugins[0].panel_titles.get("ci-detail").map(String::as_str),
            Some("CI"),
            "the panel popup's title"
        );
        let upsert = tui.try_recv().expect("the upsert reached the hub");
        assert_eq!(upsert.event, SLOT_UPSERT_EVENT);
        assert!(upsert.data.contains("CI ok"));
        let (snapshot, _) = plugin_frame_hub().subscribe_tui_with_snapshot(tenant);
        assert_eq!(
            snapshot.iter().map(|e| e.event.as_str()).collect::<Vec<_>>(),
            [HOST_STATE_EVENT, SLOT_UPSERT_EVENT],
            "a late viewer receives the state, then the widget"
        );

        plugin_frame_hub().push_host_down();
        let down = tui.try_recv().expect("the host's going down reached the hub");
        let payload: HostStatePayload = serde_json::from_str(&down.data).unwrap();
        assert!(!payload.up);
        assert_eq!(payload.plugins[0].status_bar_widgets, ["ci"]);
        let (snapshot, _) = plugin_frame_hub().subscribe_tui_with_snapshot(tenant);
        assert_eq!(
            snapshot.iter().map(|e| e.event.as_str()).collect::<Vec<_>>(),
            [HOST_STATE_EVENT],
            "no widget content of the gone host is replayed"
        );
    }

    /// A commercial `activity/item` line is routed only when the deployment is
    /// commercial; on OSS the pump drops it (the activity channel stays silent).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn pump_stdout_gates_activity_on_commercial() {
        let t = crate::plugin_frames::DEFAULT_TENANT;
        let mut activity_oss = plugin_frame_hub().subscribe_activity(t);
        let line = concat!(
            r#"{"method":"activity/item","params":{"contributionId":"w:act","item":{"kind":"review.performed","sortKey":1,"ts":1,"title":"Reviewed","body":""}}}"#,
            "\n",
        );
        // OSS: dropped.
        pump_stdout(line.as_bytes(), false, None).await;
        assert!(
            activity_oss.try_recv().is_err(),
            "OSS must not route the commercial activity item"
        );

        // Commercial: routed as a sanitized snapshot.
        let mut activity_com = plugin_frame_hub().subscribe_activity(t);
        pump_stdout(line.as_bytes(), true, None).await;
        let ev = activity_com.try_recv().expect("commercial routes the activity item");
        assert_eq!(ev.event, ah_plugin_protocol::relay::ACTIVITY_STATE_EVENT);
    }
}
