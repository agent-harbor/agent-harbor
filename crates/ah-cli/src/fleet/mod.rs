// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Connect M2: daemon-owned automatic fleet enrollment.
//!
//! This module is the whole of "the daemon is running and I am signed in" as a
//! mechanism. It implements Executor-Enrollment.md §2.4.2 (how the daemon
//! enrolls itself) under the ownership rule of §2.4.4 (`source = "auto"` rows
//! are daemon-owned; `operator` rows are never touched), and the daemon-side
//! lifecycle of Auto-Daemonization.md §_Automatic fleet enrollment_.
//!
//! # The shape of a reconciliation pass
//!
//! One pass is a pure function of two inputs — the platform session store that
//! `ah login` writes, and `enrollments.toml` — plus one configuration key,
//! `daemon.accept-remote-tasks`:
//!
//! * every platform session must have an `auto` row **and** a live connection
//!   loop;
//! * every `auto` row with no matching session must be disconnected and have
//!   its identity material wiped;
//! * every `operator` row is left exactly as it is, in both directions.
//!
//! The pass is deliberately idempotent and mint-averse: a mint only happens
//! when the row has no usable SVID on disk, which is first enrollment and
//! (once M3 lands revocation recovery) after a revocation — never on every
//! daemon start (§2.4.2 step 4).
//!
//! # Why failures are written to the row
//!
//! §2.4.2 is explicit that a self-enrollment failure "is recorded on the
//! enrollment row and surfaced by `ah enroll status`, but it **never** fails
//! the user's actual command". A process-local error would not survive the
//! daemon, and the daemon idles out — so the row carries
//! [`EnrollmentEntry::last_error`] and `ah enroll status` reads it back off
//! disk.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use ah_enroll_config::{
    EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState, IdentityProviderKind,
    RegistryLock,
};

use crate::enroll::derive_name_from_server;
use crate::enroll::paths::EnrollmentPaths;
use crate::login::session::{SessionEntry, SessionStore};
use crate::server::enrollment_pool::EnrollmentPool;

/// Config key governing the "Let me start tasks on this computer from
/// anywhere" mode (Configuration.md §Keys, Auto-Daemonization.md §_Resident
/// modes_). The user-facing surface (`ah daemon remote-tasks`) lands in M4;
/// M2 honors the key.
pub const ACCEPT_REMOTE_TASKS_POINTER: &str = "/daemon/accept-remote-tasks";

/// How long the self-enroll mint may take before the pass gives up on it.
///
/// Bounded because reconciliation runs on a background task that the daemon's
/// shutdown path waits on; an unbounded HTTP call to an unreachable server
/// would turn "my laptop is offline" into "the daemon will not exit".
const MINT_TIMEOUT: Duration = Duration::from_secs(30);

/// Inputs a reconciliation pass reads. Constructed from the process
/// environment by [`FleetContext::for_host`], or explicitly by tests.
#[derive(Clone, Debug)]
pub struct FleetContext {
    /// Enrollment-daemon state directory and control socket.
    pub paths: EnrollmentPaths,
    /// `{credentials_dir}/vault/session.json` — what `ah login` writes.
    pub session_path: PathBuf,
    /// `daemon.accept-remote-tasks`. When false, the pass keeps every operator
    /// row and removes every auto row, so the machine stays signed in and able
    /// to reach the fleet while contributing no capacity.
    pub accept_remote_tasks: bool,
}

impl FleetContext {
    /// Resolve the reconciler's inputs the way the daemon sees them.
    ///
    /// `config` is the already-merged configuration the caller loaded, so the
    /// daemon and the CLI cannot disagree about `daemon.accept-remote-tasks`
    /// or about which credentials directory holds the session store.
    pub fn for_host(config: &crate::config::ConfigResult) -> Result<Self> {
        let credentials_dir = crate::login::credentials_dir(config)
            .context("resolve credentials dir for fleet reconciliation")?;
        Self::for_resolved(&config.resolved_json, &credentials_dir)
    }

    /// [`FleetContext::for_host`]'s body, taking the merged configuration
    /// document and the credentials directory directly.
    ///
    /// Split out so the state-directory resolution can be driven from a test
    /// without staging a whole config tree (and a login store) on disk;
    /// `for_host` is a two-line delegation to it, so what the test pins is the
    /// production path.
    pub(crate) fn for_resolved(
        resolved_json: &serde_json::Value,
        credentials_dir: &std::path::Path,
    ) -> Result<Self> {
        // Honour `[enrollment] state-dir`. The per-user daemon owns the `auto`
        // rows of the same `enrollments.toml` whose `operator` rows
        // `ah server enrollment-agent` owns (§2.4.4); hardcoding the XDG
        // default here would give an operator who relocated the state
        // directory two registries instead of the one the split assumes.
        let paths = EnrollmentPaths::resolve_for_host(resolved_json, None, None)
            .context("resolve enrollment-daemon paths for fleet reconciliation")?;
        Ok(Self {
            paths,
            session_path: SessionStore::path_in(credentials_dir),
            accept_remote_tasks: accept_remote_tasks_from_resolved(resolved_json),
        })
    }
}

/// Read `daemon.accept-remote-tasks` out of the merged configuration.
///
/// Defaults to **true**: Auto-Daemonization.md §_The mode matrix_ makes
/// "accept remote tasks" on by default when signed in, and a machine whose
/// owner just signed in but which contributes nothing is not much of a fleet
/// member. A non-boolean value is a configuration mistake, not a licence to
/// pick a side, so it is logged and the default stands.
pub fn accept_remote_tasks_from_config(config: &crate::config::ConfigResult) -> bool {
    accept_remote_tasks_from_resolved(&config.resolved_json)
}

/// [`accept_remote_tasks_from_config`] against an already-merged document.
pub fn accept_remote_tasks_from_resolved(resolved_json: &serde_json::Value) -> bool {
    match resolved_json.pointer(ACCEPT_REMOTE_TASKS_POINTER) {
        None => true,
        Some(serde_json::Value::Bool(value)) => *value,
        Some(other) => {
            warn!(
                component = "ah-fleet-reconcile",
                key = "daemon.accept-remote-tasks",
                value = %other,
                "daemon.accept-remote-tasks is not a boolean; using the default (true)"
            );
            true
        }
    }
}

/// One row's reconciliation failure, as recorded and reported.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReconcileFailure {
    pub name: String,
    pub server: String,
    pub error: String,
}

/// What a pass did. Serialized as the `ReconcileFleet` RPC's success payload.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReconcileSummary {
    /// Whether the pass was allowed to keep auto rows at all.
    pub accept_remote_tasks: bool,
    /// Auto rows that exist and have usable identity material after the pass.
    pub enrolled: Vec<String>,
    /// Rows for which this pass performed a self-enroll mint. Empty on a
    /// steady-state start — §2.4.2 step 4.
    pub minted: Vec<String>,
    /// Auto rows torn down (their session is gone, or remote tasks are off).
    pub removed: Vec<String>,
    /// Rows left alone because a human owns them (§2.4.4).
    pub operator_rows_untouched: Vec<String>,
    /// Per-row failures. Recorded on the row; never fatal.
    pub failures: Vec<ReconcileFailure>,
}

impl ReconcileSummary {
    /// Compact JSON rendering, for the control-socket reply and the logs.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|err| {
            format!("{{\"error\":\"failed to serialize reconcile summary: {err}\"}}")
        })
    }
}

/// Per-enrollment identity directory for a daemon-written auto row.
///
/// Must agree with `production_connector::identity_dir_for_bootstrap_source`,
/// which is what actually writes the SVID: the reconciler's "is a valid SVID
/// already present?" test (§2.4.2 step 4) is only meaningful if it looks where
/// the connector puts one. Both resolve `<per-enrollment dir>/<name>`.
fn identity_dir(paths: &EnrollmentPaths, name: &str) -> PathBuf {
    paths.per_enrollment_dir(name).join(name)
}

/// Path of the bootstrap payload an auto row redeems on first connect.
fn bootstrap_source_path(paths: &EnrollmentPaths, name: &str) -> PathBuf {
    paths.per_enrollment_dir(name).join("bootstrap.json")
}

/// Whether usable identity material is already on disk for `name`.
///
/// This is §2.4.2 step 4's "a still-valid SVID is present, so skip the mint".
/// It deliberately checks only for presence, not for expiry: the connector is
/// the component that learns an SVID is no longer accepted (it is the one that
/// presents it), and duplicating a validity judgement here would give the
/// daemon two answers to one question. A materially-expired SVID surfaces as a
/// connect failure and is handled by M3's revocation recovery.
fn has_identity_material(paths: &EnrollmentPaths, name: &str) -> bool {
    let dir = identity_dir(paths, name);
    dir.join("cert.pem").is_file() && dir.join("key.pem").is_file()
}

/// Whether a row can be handed to the connection pool at all.
///
/// A row whose mint failed exists only to carry the diagnostic; giving it to
/// the pool would produce an endless connect/backoff loop against identity
/// material that was never written, and bury the real error under the
/// connector's.
fn row_is_connectable(paths: &EnrollmentPaths, entry: &EnrollmentEntry) -> bool {
    entry.bootstrap_source.is_some() || has_identity_material(paths, &entry.name)
}

/// Whether an unredeemed, unexpired self-enroll capability is already staged
/// for `name`.
///
/// A mint the daemon has not spent yet is still a mint. Two reconciliation
/// passes overlap routinely — `ah login` writes the session, spawns the daemon
/// (whose startup pass reconciles) and then pokes it (which reconciles again) —
/// and without this test the second pass would see "no SVID on disk", mint a
/// second capability, and spend the user's §2.4.5 rate-limit budget on a
/// certificate it already has a ticket for.
///
/// The token's own `exp` is the liveness test rather than the file's presence:
/// a capability is single-use and ≤15 minutes, so a staged token that has aged
/// out would otherwise strand the enrollment for as long as the file survived.
/// An unparseable payload is treated as absent, which fails toward minting a
/// fresh, usable one.
fn staged_capability_is_usable(paths: &EnrollmentPaths, name: &str) -> bool {
    let path = bootstrap_source_path(paths, name);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(token) = payload
        .get("enrollment")
        .and_then(|enrollment| enrollment.get("token"))
        .and_then(serde_json::Value::as_str)
    else {
        // The connector scrubs the token once it has been redeemed, so its
        // absence means either "already spent" (in which case the identity
        // check above is the one that matters) or "never staged".
        return false;
    };
    match crate::enroll::bootstrap_token_expiry_unix(token) {
        // Leave a small margin: a capability about to expire is not worth
        // waiting a whole reconciliation cycle to replace.
        Some(exp) => exp > chrono::Utc::now().timestamp() + 30,
        None => false,
    }
}

/// Run one reconciliation pass and persist the result.
///
/// Returns the summary **and** the registry as saved, so the caller can bring
/// the connection pool in line without re-reading (and racing) the file.
///
/// Errors returned here are failures to *run the pass at all* (the lock could
/// not be taken, the registry is unparseable). Per-row failures are recorded in
/// the summary and on the row; they are never errors, because §2.4.2 forbids
/// them from reaching the user's command.
pub async fn reconcile_once(ctx: &FleetContext) -> Result<(ReconcileSummary, EnrollmentRegistry)> {
    let registry_path = ctx.paths.registry_path();

    // Serialize the whole read-modify-write against `ah enroll install`'s.
    // Acquired off the runtime because `flock` blocks the calling thread.
    let lock_path = registry_path.clone();
    let _lock = tokio::task::spawn_blocking(move || RegistryLock::acquire(&lock_path))
        .await
        .context("join enrollment-registry lock acquisition")?
        .context("acquire the enrollment-registry lock")?;

    let mut registry = EnrollmentRegistry::load_or_default(&registry_path)
        .with_context(|| format!("load {}", registry_path.display()))?;

    let store = SessionStore::load(&ctx.session_path)
        .with_context(|| format!("load platform session store {}", ctx.session_path.display()))?;

    let mut summary = ReconcileSummary {
        accept_remote_tasks: ctx.accept_remote_tasks,
        ..ReconcileSummary::default()
    };

    // --- Desired auto rows -------------------------------------------------
    //
    // `daemon.accept-remote-tasks = false` makes the desired set empty without
    // touching the sessions themselves: the user stays signed in, credential
    // sync and remote fleet access keep working, and only this machine's
    // capacity is withheld (Configuration.md §Keys).
    let sessions: Vec<&SessionEntry> = if ctx.accept_remote_tasks {
        store.entries().collect()
    } else {
        Vec::new()
    };

    let mut desired_names: Vec<String> = Vec::with_capacity(sessions.len());
    for session in sessions {
        let name = match derive_name_from_server(&session.server) {
            Ok(name) => name,
            Err(err) => {
                warn!(
                    component = "ah-fleet-reconcile",
                    server = %session.server,
                    error = %format!("{err:#}"),
                    "platform session names a server this host cannot turn into an enrollment name; skipping"
                );
                continue;
            }
        };
        desired_names.push(name.clone());

        // §2.4.4: the daemon has no authority over a row a human asserted.
        // This is checked before anything else so no branch below can reach an
        // operator row by accident.
        if registry.get(&name).is_some_and(|row| !row.is_daemon_owned()) {
            summary.operator_rows_untouched.push(name.clone());
            continue;
        }

        match ensure_auto_row(ctx, &mut registry, &name, session).await {
            Ok(EnsureOutcome::Kept) => summary.enrolled.push(name),
            Ok(EnsureOutcome::Minted) => {
                summary.minted.push(name.clone());
                summary.enrolled.push(name);
            }
            Err(err) => {
                let error = format!("{err:#}");
                warn!(
                    component = "ah-fleet-reconcile",
                    enrollment = %name,
                    server = %session.server,
                    error = %error,
                    "automatic fleet enrollment failed; recorded on the row and not escalated"
                );
                record_failure(&mut registry, &name, &session.server, &error);
                summary.failures.push(ReconcileFailure {
                    name,
                    server: session.server.clone(),
                    error,
                });
            }
        }
    }

    // --- Auto rows whose session is gone ----------------------------------
    let orphaned: Vec<String> = registry
        .enrollments
        .iter()
        .filter(|row| row.is_daemon_owned() && !desired_names.iter().any(|name| name == &row.name))
        .map(|row| row.name.clone())
        .collect();
    for name in orphaned {
        registry.remove(&name);
        wipe_identity_material(ctx, &name);
        info!(
            component = "ah-fleet-reconcile",
            enrollment = %name,
            "auto enrollment removed and its identity material wiped"
        );
        summary.removed.push(name);
    }

    // Record every operator row we were aware of, not just the ones that
    // happened to collide with a session, so the summary can be asserted
    // against directly.
    for row in &registry.enrollments {
        if !row.is_daemon_owned() && !summary.operator_rows_untouched.contains(&row.name) {
            summary.operator_rows_untouched.push(row.name.clone());
        }
    }
    summary.operator_rows_untouched.sort();
    summary.enrolled.sort();
    summary.minted.sort();
    summary.removed.sort();

    registry
        .save_atomic(&registry_path)
        .with_context(|| format!("save {}", registry_path.display()))?;

    Ok((summary, registry))
}

/// Outcome of bringing one auto row in line.
enum EnsureOutcome {
    /// The row already had usable identity material; no mint was performed.
    Kept,
    /// A self-enroll capability was minted and staged for redemption.
    Minted,
}

/// Ensure `name` has an `auto` row backed by usable identity material.
async fn ensure_auto_row(
    ctx: &FleetContext,
    registry: &mut EnrollmentRegistry,
    name: &str,
    session: &SessionEntry,
) -> Result<EnsureOutcome> {
    let existing = registry.get(name).cloned();

    // §2.4.2 step 4: with identity material already on disk, the daemon
    // reconnects with the stored identity and skips the mint entirely. A mint
    // happens on first enrollment and after a revocation, never on every
    // daemon start.
    if has_identity_material(&ctx.paths, name) || staged_capability_is_usable(&ctx.paths, name) {
        let mut row = existing.clone().unwrap_or_else(|| auto_row_skeleton(name, &session.server));
        // Repair the narrow window where a previous pass staged the payload and
        // then died before saving the registry: the capability is on disk and
        // usable, so point the row at it rather than minting a second one.
        let staged = bootstrap_source_path(&ctx.paths, name);
        if row.bootstrap_source.is_none() && staged.is_file() {
            row.identity_provider = IdentityProviderKind::Spiffe;
            row.bootstrap_source = Some(staged);
        }
        registry.upsert(EnrollmentEntry {
            remote_server: session.server.clone(),
            source: EnrollmentSource::Auto,
            last_error: None,
            ..row
        });
        return Ok(EnsureOutcome::Kept);
    }

    // No identity yet. Mint one with the platform session we already hold —
    // §2.4.2 steps 1-3. Nothing is typed and no administrator is in the loop.
    let device_id = ah_device_id::DeviceIdentity::for_host(&ctx.paths.state_dir)
        .context("derive this host's device identity")?
        .resolve()
        .context("resolve this host's device id")?;
    let device_name = session
        .device_name
        .clone()
        .unwrap_or_else(|| ah_device_id::resolve_device_name(None));

    let mint = mint_self_enroll_token(session, device_id.as_str(), &device_name).await?;

    let bootstrap_path =
        stage_bootstrap_payload(ctx, name, &mint.executor_id, &mint.bootstrap_token)
            .context("stage the self-enroll bootstrap payload")?;

    let row = existing.unwrap_or_else(|| auto_row_skeleton(name, &session.server));
    registry.upsert(EnrollmentEntry {
        remote_server: session.server.clone(),
        fleet_url: Some(mint.fleet_url.clone()),
        // The bootstrap-redeeming path is the SPIFFE provider's: it redeems the
        // staged token at `POST /api/v1/executors/enroll`, writes the SVID, and
        // only then dials. Same code path `ah enroll install --bootstrap-token`
        // produces, which is what makes the operator and automatic flows one
        // mechanism rather than two.
        identity_provider: IdentityProviderKind::Spiffe,
        bootstrap_source: Some(bootstrap_path),
        state: EnrollmentState::Active,
        source: EnrollmentSource::Auto,
        last_error: None,
        ..row
    });

    info!(
        component = "ah-fleet-reconcile",
        enrollment = %name,
        executor_id = %mint.executor_id,
        fleet_url = %mint.fleet_url,
        "minted a self-enroll capability for this device"
    );
    Ok(EnsureOutcome::Minted)
}

/// A fresh daemon-owned row for `name`, before identity is attached.
fn auto_row_skeleton(name: &str, server: &str) -> EnrollmentEntry {
    EnrollmentEntry::new(name, server).with_source(EnrollmentSource::Auto)
}

/// Record a per-row failure so `ah enroll status` can report it (§2.4.2).
///
/// When no row exists yet the failure still needs a home, so a bare auto row is
/// created to carry it. That row has no `bootstrap_source` and no identity
/// material, so [`row_is_connectable`] keeps it out of the connection pool: it
/// is a diagnostic, not an enrollment.
fn record_failure(registry: &mut EnrollmentRegistry, name: &str, server: &str, error: &str) {
    if let Some(row) = registry.get_mut(name) {
        // Defensive: `reconcile_once` already refuses to reach an operator row,
        // and this keeps that true even if a future caller forgets.
        if row.is_daemon_owned() {
            row.last_error = Some(error.to_string());
        }
        return;
    }
    let mut row = auto_row_skeleton(name, server);
    row.last_error = Some(error.to_string());
    registry.upsert(row);
}

/// Delete everything this host holds for a removed auto enrollment.
///
/// §2.4.4: a row whose session was removed by `ah logout` is "disconnected and
/// its identity wiped". Wiping is the point — leaving the SVID behind would let
/// the next daemon start silently re-enroll a machine whose owner explicitly
/// signed out.
fn wipe_identity_material(ctx: &FleetContext, name: &str) {
    let dir = ctx.paths.per_enrollment_dir(name);
    if !dir.exists() {
        return;
    }
    if let Err(err) = std::fs::remove_dir_all(&dir) {
        warn!(
            component = "ah-fleet-reconcile",
            enrollment = %name,
            path = %dir.display(),
            error = %err,
            "failed to wipe the identity material of a removed auto enrollment"
        );
    }
}

/// The self-enroll mint's answer, as this module needs it.
struct MintedCapability {
    executor_id: String,
    bootstrap_token: String,
    fleet_url: String,
}

/// `POST {server}/api/v1/executors/self-enroll` with the platform session's
/// bearer token (§2.4.2 step 2).
async fn mint_self_enroll_token(
    session: &SessionEntry,
    device_id: &str,
    device_name: &str,
) -> Result<MintedCapability> {
    let base = url::Url::parse(&session.server)
        .with_context(|| format!("platform session server is not a URL: {}", session.server))?;
    let url = base
        .join("/api/v1/executors/self-enroll")
        .context("build the self-enroll URL")?;

    let client = reqwest::Client::builder()
        .timeout(MINT_TIMEOUT)
        .build()
        .context("build the self-enroll HTTP client")?;
    let response = client
        .post(url.clone())
        .bearer_auth(&session.access_token)
        .json(&serde_json::json!({
            "device_id": device_id,
            "device_name": device_name,
            "platform": {
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
            },
        }))
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;

    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    if !status.is_success() {
        // The 403 body names the withholding policy (§2.4.5) and the 409 names
        // the outstanding enrollment; both are exactly what an operator needs
        // in `ah enroll status`, so carry the server's own words rather than
        // paraphrasing them.
        anyhow::bail!("self-enroll refused: HTTP {status}: {}", summarize(&body));
    }
    let minted: SelfEnrollResponse =
        serde_json::from_slice(&body).context("decode the self-enroll response")?;
    Ok(MintedCapability {
        executor_id: minted.executor_id,
        bootstrap_token: minted.bootstrap_token,
        fleet_url: minted.fleet_url,
    })
}

/// The subset of `MintBootstrapTokenResponse` (API.md §Executor Fleet) the
/// daemon consumes. Declared locally rather than importing the handler's type
/// so the daemon does not take a compile-time dependency on the REST server it
/// talks to over HTTP.
#[derive(Debug, Deserialize)]
struct SelfEnrollResponse {
    executor_id: String,
    bootstrap_token: String,
    fleet_url: String,
}

/// A short, secret-free rendering of an error body.
///
/// Error bodies from this route carry policy names and codes, never
/// credentials; the length cap is there so a proxy's HTML error page cannot
/// turn one failed mint into a megabyte in `enrollments.toml`.
fn summarize(body: &[u8]) -> String {
    const MAX: usize = 512;
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.len() <= MAX {
        return trimmed.to_string();
    }
    format!("{}…", &trimmed[..MAX])
}

/// Write the `bootstrap.json` the SPIFFE connector redeems.
///
/// Same shape `ah enroll install --bootstrap-token` writes
/// (`crate::enroll::write_bootstrap_source`): `vm_id` is the
/// server-authoritative executor identity that the QUIC `Hello` must present,
/// and `enrollment.token` is the single-use capability. Mode 0600, written to a
/// temp file and renamed, so a racing connector never sees a partial payload.
fn stage_bootstrap_payload(
    ctx: &FleetContext,
    name: &str,
    executor_id: &str,
    token: &str,
) -> Result<PathBuf> {
    use std::io::Write as _;

    let dir = ctx.paths.per_enrollment_dir(name);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 {}", dir.display()))?;
    }

    let path = bootstrap_source_path(&ctx.paths, name);
    let tmp = dir.join(format!(".bootstrap.json.{}.tmp", uuid::Uuid::new_v4()));
    let payload = serde_json::json!({
        "vm_id": executor_id,
        "enrollment": { "token": token },
    });
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    serde_json::to_writer(&mut file, &payload).context("serialize the bootstrap payload")?;
    file.write_all(b"\n").context("finish the bootstrap payload")?;
    file.sync_all().context("sync the bootstrap payload")?;
    drop(file);
    std::fs::rename(&tmp, &path)
        .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))?;
    Ok(path)
}

/// The auto rows a reconciled registry wants connection loops for.
///
/// Operator rows are excluded because the per-user daemon does not own them:
/// they belong to `ah server enrollment-agent`, the §2.3 per-host multiplexer
/// an operator installs. Rows with no identity material are excluded because
/// they exist only to carry a diagnostic.
fn connectable_auto_rows(ctx: &FleetContext, registry: &EnrollmentRegistry) -> EnrollmentRegistry {
    EnrollmentRegistry {
        version: registry.version,
        // The pool's `default` slot selects which enrollment an untagged local
        // AHR record is routed to. The per-user daemon's pool holds only auto
        // rows, so carrying the registry-wide default (which may name an
        // operator row this pool does not run) would point the router at a
        // handle that is not there.
        default: None,
        enrollments: registry
            .enrollments
            .iter()
            .filter(|row| row.is_daemon_owned() && row_is_connectable(&ctx.paths, row))
            .cloned()
            .collect(),
    }
}

/// Run a pass and bring `pool`'s connection loops in line with its result.
///
/// This is the whole of deliverable 1: rows *and* loops, in one place, under
/// one lock. Passing `pool = None` performs the registry half only — which is
/// what `ah logout` does when no daemon is running and there are therefore no
/// loops to tear down.
pub async fn reconcile_and_apply(
    ctx: &FleetContext,
    pool: Option<&Arc<EnrollmentPool>>,
) -> Result<ReconcileSummary> {
    let (summary, registry) = reconcile_once(ctx).await?;
    if let Some(pool) = pool {
        let desired = connectable_auto_rows(ctx, &registry);
        let (added, removed, updated) = pool.reload(&desired).await;
        info!(
            component = "ah-fleet-reconcile",
            added = added.len(),
            removed = removed.len(),
            updated = updated.len(),
            "enrollment pool reconciled against the auto rows"
        );
    }
    Ok(summary)
}

/// Run a pass, logging rather than propagating any failure.
///
/// Auto-Daemonization.md §_Automatic fleet enrollment_ step 3: a reconciliation
/// error "does not fail the command that spawned the daemon and does not stop
/// the daemon from serving local work. A machine with no network is a fully
/// functional Agent Harbor install." This is the entry point the daemon's
/// background task and the `ReconcileFleet` RPC both use, so there is exactly
/// one place where that promise is kept.
pub async fn reconcile_never_failing(
    ctx: &FleetContext,
    pool: Option<&Arc<EnrollmentPool>>,
) -> ReconcileSummary {
    match reconcile_and_apply(ctx, pool).await {
        Ok(summary) => {
            info!(
                component = "ah-fleet-reconcile",
                enrolled = summary.enrolled.len(),
                minted = summary.minted.len(),
                removed = summary.removed.len(),
                failures = summary.failures.len(),
                accept_remote_tasks = summary.accept_remote_tasks,
                "fleet reconciliation pass complete"
            );
            summary
        }
        Err(err) => {
            warn!(
                component = "ah-fleet-reconcile",
                error = %format!("{err:#}"),
                "fleet reconciliation pass could not run; local work is unaffected"
            );
            ReconcileSummary {
                accept_remote_tasks: ctx.accept_remote_tasks,
                failures: vec![ReconcileFailure {
                    name: String::new(),
                    server: String::new(),
                    error: format!("{err:#}"),
                }],
                ..ReconcileSummary::default()
            }
        }
    }
}

/// Wipe one server's auto enrollment without consulting the login store.
///
/// `ah logout` removes the session and then runs a normal pass, which is what
/// actually tears the row down. This helper exists for the case where the
/// server could not be resolved from configuration at all: the caller then
/// knows the name it wants gone but cannot rely on the session store to imply
/// it. Operator rows are refused here as everywhere else.
pub fn forget_auto_enrollment(ctx: &FleetContext, server: &str) -> Result<bool> {
    let registry_path = ctx.paths.registry_path();
    let _lock =
        RegistryLock::acquire(&registry_path).context("acquire the enrollment-registry lock")?;
    let name = derive_name_from_server(server)?;
    let mut registry = EnrollmentRegistry::load_or_default(&registry_path)
        .with_context(|| format!("load {}", registry_path.display()))?;
    match registry.get(&name) {
        Some(row) if row.is_daemon_owned() => {}
        _ => return Ok(false),
    }
    registry.remove(&name);
    wipe_identity_material(ctx, &name);
    registry
        .save_atomic(&registry_path)
        .with_context(|| format!("save {}", registry_path.display()))?;
    Ok(true)
}

// =============================================================================
// Poking the daemon (Auto-Daemonization.md §_Automatic fleet enrollment_ step 2)
// =============================================================================

/// Whether the caller wants a daemon spawned when none is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonSpawn {
    /// `ah login`: "logging in is precisely the moment the user asked to be
    /// reachable", so a missing daemon is started rather than reported.
    IfAbsent,
    /// `ah logout`: signing out must never bring a daemon up. With no daemon
    /// running there are no connection loops to tear down, and the registry
    /// half of the teardown has already happened in-process.
    Never,
}

/// Ask the per-user daemon to reconcile the fleet now.
///
/// Returns the daemon's JSON summary, or `None` when [`DaemonSpawn::Never`] was
/// requested and no daemon is running.
///
/// Every failure below is the caller's to *report*, never to fail on: a user
/// who signed in successfully has signed in, whatever the fleet did afterwards
/// (§2.4.2).
pub async fn poke_daemon_reconcile(spawn: DaemonSpawn) -> Result<Option<String>> {
    let mut stream = match spawn {
        DaemonSpawn::IfAbsent => {
            let opts = crate::rest_cli::strict_local_daemon_ensure_options()
                .context("resolve the local daemon's control socket")?;
            ah_daemon::client::ensure_daemon_running(opts)
                .await
                .context("reach the per-user daemon's control socket")?
        }
        DaemonSpawn::Never => {
            // Connect by path rather than through `ensure_daemon_running`,
            // which would fork a daemon when none answers. Signing out must
            // never bring one up; with no daemon running there is nothing to
            // tear down that the in-process registry pass has not already done.
            let pid_file_path = crate::daemon::resolve_active_pid_file_path();
            let control_sock = match crate::daemon::read_pid_file_opt(&pid_file_path) {
                Ok(Some(pid)) if crate::daemon::is_pid_alive(pid.pid) => pid.control_sock,
                _ => return Ok(None),
            };
            match ah_ipc::connect(&control_sock).await {
                Ok(stream) => Box::new(stream) as ah_ipc::BoxedIpcStream,
                // The daemon exited between reading its PID file and dialing
                // it. That is the "no daemon running" case, not an error.
                Err(err) => {
                    tracing::debug!(
                        component = "ah-fleet-reconcile",
                        socket = %control_sock.display(),
                        error = %err,
                        "no daemon answered the control socket; nothing to poke"
                    );
                    return Ok(None);
                }
            }
        }
    };
    let summary = ah_daemon::rpc::client::reconcile_fleet_on_stream(&mut stream)
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))
        .context("ask the daemon to reconcile the fleet")?;
    Ok(Some(summary))
}

/// Poke the daemon, reducing any failure to a warning.
///
/// This is what `ah login` and `ah logout` call. The separation from
/// [`poke_daemon_reconcile`] is deliberate: the fallible function is the one
/// tests drive, and this one is the single place the "never fails the user's
/// command" rule is applied, so it cannot be forgotten at one of the two call
/// sites.
pub async fn poke_daemon_reconcile_best_effort(spawn: DaemonSpawn) -> Option<String> {
    match poke_daemon_reconcile(spawn).await {
        Ok(summary) => summary,
        Err(err) => {
            warn!(
                component = "ah-fleet-reconcile",
                error = %format!("{err:#}"),
                "could not ask the daemon to reconcile the fleet; the next daemon start will"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::path::PathBuf;

    use ah_enroll_config::{
        EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState,
        IdentityProviderKind,
    };

    use super::FleetContext;

    /// Per-test log file. Project testing guideline: each test captures its full
    /// output to a unique file and prints only the path on failure, so a failing
    /// run is diagnosable without flooding the console.
    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let dir = PathBuf::from("target/test-logs/ah-cli/fleet");
            std::fs::create_dir_all(&dir).expect("create fleet test log dir");
            let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
            let mut file = std::fs::File::create(&path).expect("create fleet test log");
            writeln!(file, "test={name}").expect("write fleet test log header");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write fleet test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = self.file.flush();
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    fn operator_row(name: &str, server: &str) -> EnrollmentEntry {
        EnrollmentEntry {
            name: name.to_string(),
            remote_server: server.to_string(),
            fleet_url: None,
            identity_provider: IdentityProviderKind::Spiffe,
            identity_spiffe_socket: None,
            identity_cert: None,
            identity_key: None,
            identity_vault_addr: None,
            identity_vault_mount: None,
            identity_vault_role: None,
            identity_vault_token: None,
            identity_exec_command: None,
            bootstrap_source: None,
            state: EnrollmentState::Active,
            source: EnrollmentSource::Operator,
            last_error: None,
        }
    }

    /// Fleet Connect M2 defect B: the per-user daemon must reconcile against the
    /// registry the operator configured, not the XDG default.
    ///
    /// M2 splits one `enrollments.toml` between two owners — this daemon runs
    /// the `auto` rows, `ah server enrollment-agent` runs the `operator` rows.
    /// The reconciler used to call `EnrollmentPaths::resolve(None, None)`, which
    /// hardcodes the XDG default state directory, so an operator who relocated
    /// the enrollment state got two registries instead of the single one the
    /// split assumes: `auto` rows in the XDG default and `operator` rows in the
    /// configured directory, neither process aware of the other's.
    ///
    /// The assertion is deliberately in two halves. The first pins the resolved
    /// path, and runs first so a regression cannot proceed to drive a
    /// reconciliation pass against the developer's real registry. The second
    /// shows the resolution is load-bearing rather than cosmetic: a pass over
    /// the configured directory sees, and preserves, the operator row staged
    /// there (§2.4.4), which it could only have read from that file.
    #[tokio::test]
    async fn test_daemon_pool_honors_operator_state_dir() {
        let mut log = TestLog::new("test_daemon_pool_honors_operator_state_dir");

        let operator_state = tempfile::TempDir::new().expect("create operator state dir");
        let credentials = tempfile::TempDir::new().expect("create credentials dir");

        // The one thing an operator who relocated the state directory declares.
        let resolved_json = serde_json::json!({
            "enrollment": { "state-dir": operator_state.path().to_string_lossy() }
        });

        // Stage the operator's own registry there, the way
        // `ah enroll --state-dir <dir> install` would have.
        let mut staged = EnrollmentRegistry::default();
        staged.upsert(operator_row("ops", "https://ops.example.com"));
        staged
            .save_atomic(&operator_state.path().join("enrollments.toml"))
            .expect("stage the operator registry");
        log.record(format!(
            "staged registry at {}",
            operator_state.path().display()
        ));

        let ctx = FleetContext::for_resolved(&resolved_json, credentials.path())
            .expect("resolve the fleet context");
        log.record(format!(
            "resolved state_dir={}",
            ctx.paths.state_dir.display()
        ));

        assert_eq!(
            ctx.paths.state_dir,
            operator_state.path(),
            "the per-user daemon resolved {} instead of the configured enrollment state dir {}; \
             `auto` and `operator` rows would land in two different registries",
            ctx.paths.state_dir.display(),
            operator_state.path().display()
        );

        // No platform session exists (the credentials dir is empty), so the pass
        // adds no `auto` row and must leave the operator row exactly as it is.
        let (summary, registry) = super::reconcile_once(&ctx).await.expect("reconciliation pass");
        log.record(format!("summary={}", summary.to_json()));

        assert_eq!(
            summary.operator_rows_untouched,
            vec!["ops".to_string()],
            "the pass did not see the operator row staged in the configured state dir; \
             summary={}",
            summary.to_json()
        );
        assert!(
            registry.get("ops").is_some(),
            "the operator row vanished from the configured registry; summary={}",
            summary.to_json()
        );
    }
}
