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
//! * every `operator` row is left exactly as it is, in both directions;
//! * of two `auto` rows that hold one hub executor (two sessions for one hub
//!   under two URLs), only the one with the newest issuance is live; the other
//!   is parked — kept, never minted for, never connected — with a diagnostic
//!   naming the sign-in to remove ([`duplicate_auto_rows`]).
//!
//! The pass is deliberately idempotent and mint-averse: a mint only happens
//! when the row has no usable SVID on disk, which is first enrollment and
//! (once M3 lands revocation recovery) after a revocation — never on every
//! daemon start (§2.4.2 step 4).
//!
//! # Why failures are written to the row
//!
//! §2.4.2 is explicit that a self-enrollment failure "is recorded on the
//! enrollment row and surfaced by `ah login status`, but it **never** fails
//! the user's actual command". A process-local error would not survive the
//! daemon, which may stop or be restarted at any time — so the row carries
//! [`EnrollmentEntry::last_error`] and `ah login status` reads it back off
//! disk.

pub mod declared;
pub mod test_isolation;
pub mod vault_join;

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
use crate::server::enrollment_pool::{EnrollmentPool, RemintRefusal};

/// Config key governing the "Let me start tasks on this computer from
/// anywhere" mode (Configuration.md §Keys, Auto-Daemonization.md §_Resident
/// modes_). The user-facing surface (`ah server remote-tasks`) lands in M4;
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
    /// The `[servers.<name>] enroll = true` declarations of the merged
    /// configuration (Self-Hosted-Fleet.md §3.2.1). Their rows are wanted
    /// whether or not a session exists; only the daemon's context
    /// ([`FleetContext::for_daemon`]) may exchange their keys for sessions.
    pub declared: declared::DeclaredEnrollments,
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
        let mut ctx = Self::for_resolved(&config.resolved_json, &credentials_dir)?;
        ctx.declared = declared::DeclaredEnrollments::from_config(config);
        Ok(ctx)
    }

    /// [`FleetContext::for_host`] for the per-user daemon: the one context
    /// that signs in for a declared enrollment by exchanging its API key.
    pub fn for_daemon(config: &crate::config::ConfigResult) -> Result<Self> {
        let credentials_dir = crate::login::credentials_dir(config)
            .context("resolve credentials dir for fleet reconciliation")?;
        let mut ctx = Self::for_resolved(&config.resolved_json, &credentials_dir)?;
        ctx.declared =
            declared::DeclaredEnrollments::from_config(config).with_exchange(credentials_dir);
        Ok(ctx)
    }

    /// Re-read `daemon.accept-remote-tasks` and the declarations from the
    /// host configuration, keeping everything process-scoped (the state
    /// directory, the session path, the exchange state). A configuration that
    /// cannot be loaded leaves the context as it was.
    pub fn refresh_from_host_config(&mut self) {
        match crate::config::load_host_config() {
            Ok(config) => self.refresh_from_config(&config),
            Err(err) => warn!(
                component = "ah-fleet-reconcile",
                error = %format!("{err:#}"),
                "could not re-read the host configuration; reconciling with the values this \
                 daemon already holds"
            ),
        }
    }

    /// [`FleetContext::refresh_from_host_config`] against a loaded configuration.
    pub fn refresh_from_config(&mut self, config: &crate::config::ConfigResult) {
        self.accept_remote_tasks = accept_remote_tasks_from_resolved(&config.resolved_json);
        self.declared =
            declared::DeclaredEnrollments::from_config(config).refreshed_from(&self.declared);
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
        // The hold rule (`active_hold`) dates this process from its first
        // context, before any pass could record a hold.
        let _ = process_started();
        Ok(Self {
            paths,
            session_path: SessionStore::path_in(credentials_dir),
            accept_remote_tasks: accept_remote_tasks_from_resolved(resolved_json),
            declared: declared::DeclaredEnrollments::default(),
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
    /// Auto rows kept but parked: another auto row holds the same hub executor
    /// and a newer issuance of its identity, so this one neither mints nor
    /// connects ([`duplicate_auto_rows`]). Each carries the reason as its
    /// `last_error`.
    #[serde(default)]
    pub parked: Vec<String>,
    /// Rows left alone because a human owns them (§2.4.4).
    pub operator_rows_untouched: Vec<String>,
    /// Per-row failures. Recorded on the row; never fatal.
    pub failures: Vec<ReconcileFailure>,
    /// Servers whose enrollment the configuration declares
    /// (`[servers.<name>] enroll = true`, Self-Hosted-Fleet.md §3.2.1). The
    /// declaration keeps them signed in and enrolled; `ah logout` reads this
    /// to say so.
    #[serde(default)]
    pub declared: Vec<String>,
    /// Declared servers this pass signed in to by exchanging their API key.
    /// Empty on a steady-state start, like [`Self::minted`].
    #[serde(default)]
    pub signed_in: Vec<String>,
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

/// An SVID this close to its `not_after` is not worth reconnecting with.
///
/// The margin exists so the daemon does not hand the connector a certificate
/// that will expire during the handshake it is about to start; it is small
/// because a generous one would re-mint certificates that still have useful
/// life, spending the user's §2.4.5 budget for nothing.
const SVID_EXPIRY_MARGIN: chrono::TimeDelta = chrono::TimeDelta::minutes(1);

/// Whether identity material is present on disk for `name` at all.
///
/// Presence only. [`identity_material_is_usable`] is the question §2.4.2 step 4
/// actually asks; this one exists for [`row_is_connectable`], which is about
/// whether a row has anything for the pool to work with rather than about
/// whether that thing is still good.
pub(crate) fn has_identity_material(paths: &EnrollmentPaths, name: &str) -> bool {
    let dir = identity_dir(paths, name);
    dir.join("cert.pem").is_file() && dir.join("key.pem").is_file()
}

/// Whether the SVID on disk for `name` is one the daemon can still reconnect
/// with — present **and** not expired.
///
/// This is §2.4.2 step 4's "a **still-valid** SVID is present, so skip the
/// mint". M2 deliberately implemented only the presence half and left the
/// expiry half to M3, on the reasoning that the connector is the component that
/// learns an SVID is no longer accepted. That reasoning holds for *revocation*,
/// which is a server-side decision this host cannot observe without asking —
/// and M3's revocation recovery is exactly the "ask" path. It does **not** hold
/// for expiry, which is written on the certificate the daemon is holding: an
/// expired SVID is refused by the TLS stack itself, so treating it as "identity
/// present, skip the mint" left an enrollment that could never recover on its
/// own. A machine that slept past its SVID's lifetime would come back, skip the
/// mint because two files existed, fail the handshake, and back off forever.
///
/// An unreadable or unparseable certificate is treated as unusable, which fails
/// toward minting a fresh, usable one: the cost of being wrong that way is one
/// rate-limited mint, and the cost of being wrong the other way is a machine
/// that never rejoins the fleet.
fn identity_material_is_usable(paths: &EnrollmentPaths, name: &str) -> bool {
    if !has_identity_material(paths, name) {
        return false;
    }
    let cert_path = identity_dir(paths, name).join("cert.pem");
    match svid_not_after(&cert_path) {
        Some(not_after) => not_after > chrono::Utc::now() + SVID_EXPIRY_MARGIN,
        None => {
            warn!(
                component = "ah-fleet-reconcile",
                enrollment = %name,
                path = %cert_path.display(),
                "could not read this enrollment's SVID validity; treating it as unusable \
                 so the next pass mints a replacement"
            );
            false
        }
    }
}

/// `not_after` of the leaf certificate in a PEM file, or `None` when the file
/// cannot be read or does not begin with a parseable certificate.
///
/// The leaf is the first PEM block: `redeem_bootstrap_jwt` writes the issued
/// SVID first and any intermediates after it, which is also the order rustls
/// requires of a client certificate chain (RFC 8446 §4.4.2).
pub(crate) fn svid_not_after(cert_path: &std::path::Path) -> Option<chrono::DateTime<chrono::Utc>> {
    svid_validity(cert_path).map(|(_, not_after)| not_after)
}

/// `(not_before, not_after)` of the leaf certificate in a PEM file, under the
/// same rules as [`svid_not_after`].
fn svid_validity(
    cert_path: &std::path::Path,
) -> Option<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)> {
    let raw = std::fs::read(cert_path).ok()?;
    let (_rest, pem) = x509_parser::pem::parse_x509_pem(&raw).ok()?;
    let cert = pem.parse_x509().ok()?;
    let validity = cert.validity();
    Some((
        chrono::DateTime::from_timestamp(validity.not_before.timestamp(), 0)?,
        chrono::DateTime::from_timestamp(validity.not_after.timestamp(), 0)?,
    ))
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

/// Whether a pass would mint for `name`: no usable SVID and no redeemable
/// capability staged (§2.4.2 step 4). The declared-enrollment step asks this
/// before it decides whether the session needs a fresh token.
pub(crate) fn needs_mint(paths: &EnrollmentPaths, name: &str) -> bool {
    !identity_material_is_usable(paths, name) && !staged_capability_is_usable(paths, name)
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

    // Serialize the whole read-modify-write against the unattended `ah login`'s.
    // Acquired off the runtime because `flock` blocks the calling thread.
    let lock_path = registry_path.clone();
    let _lock = tokio::task::spawn_blocking(move || RegistryLock::acquire(&lock_path))
        .await
        .context("join enrollment-registry lock acquisition")?
        .context("acquire the enrollment-registry lock")?;

    let mut registry = EnrollmentRegistry::load_or_default(&registry_path)
        .with_context(|| format!("load {}", registry_path.display()))?;

    let mut summary = ReconcileSummary {
        accept_remote_tasks: ctx.accept_remote_tasks,
        declared: ctx.declared.entries.iter().map(|decl| decl.url.clone()).collect(),
        ..ReconcileSummary::default()
    };

    // --- Declared enrollments: sign in first (Self-Hosted-Fleet.md §3.2.1) --
    //
    // Before the store is read, so a session this step stores is the one the
    // rest of the pass sees. Mint-averse: a declared server that has a session
    // and a usable SVID is not touched.
    let declared_failures = sign_in_declared(ctx, &registry, &mut summary).await;

    let store = SessionStore::load(&ctx.session_path)
        .with_context(|| format!("load platform session store {}", ctx.session_path.display()))?;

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

    let mut desired: Vec<(String, &SessionEntry)> = Vec::with_capacity(sessions.len());
    for session in sessions {
        // A test run's daemon never enrolls with a server off this host
        // (`test_isolation`), whatever session its store holds.
        if let Some(refusal) = test_isolation::refusal_under_test(&session.server) {
            warn!(component = "ah-fleet-reconcile", server = %session.server, "{refusal}");
            continue;
        }
        match derive_name_from_server(&session.server) {
            Ok(name) => desired.push((name, session)),
            Err(err) => {
                warn!(
                    component = "ah-fleet-reconcile",
                    server = %session.server,
                    error = %format!("{err:#}"),
                    "platform session names a server this host cannot turn into an enrollment name; skipping"
                );
            }
        }
    }

    let mut desired_names: Vec<String> = desired.iter().map(|(name, _)| name.clone()).collect();

    // --- Rows that duplicate another row's executor ------------------------
    //
    // Decided before any mint: minting for a duplicate is what supersedes the
    // live row's SVID (see `duplicate_auto_rows`). Only auto rows that stay
    // desired count here: those with a session and those a declaration keeps
    // without one (the declared block below). A row the user signed out of
    // (removed below) cannot count as the live holder of an executor and park
    // the row that should replace it, and a declared row running on its own
    // SVID is not superseded by a mint for its duplicate. The check after the
    // mints sees every row.
    let declared_names: Vec<String> = if ctx.accept_remote_tasks {
        ctx.declared
            .entries
            .iter()
            .filter_map(|decl| derive_name_from_server(&decl.url).ok())
            .collect()
    } else {
        Vec::new()
    };
    let parked = {
        let mut staying = registry.clone();
        staying.enrollments.retain(|row| {
            !row.is_daemon_owned()
                || desired_names.contains(&row.name)
                || declared_names.contains(&row.name)
        });
        duplicate_auto_rows(&ctx.paths, &staying)
    };

    for (name, session) in desired {
        // §2.4.4: the daemon has no authority over a row a human asserted.
        // This is checked before anything else so no branch below can reach an
        // operator row by accident.
        if registry.get(&name).is_some_and(|row| !row.is_daemon_owned()) {
            summary.operator_rows_untouched.push(name.clone());
            continue;
        }

        if let Some(keeper) = parked.get(&name) {
            park_duplicate(ctx, &mut registry, &name, keeper);
            summary.parked.push(name);
            continue;
        }

        // A declared server whose sign-in failed this pass: the stored
        // session is the one that just failed, so minting with it would only
        // replace the real reason with a 401.
        if let Some(error) = declared_failures.get(&session.server) {
            if needs_mint(&ctx.paths, &name) {
                record_declared_failure(&mut registry, &mut summary, &name, &session.server, error);
                continue;
            }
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
                if ctx.declared.find(&session.server).is_some() {
                    ctx.declared.note_failure(&session.server);
                }
                summary.failures.push(ReconcileFailure {
                    name,
                    server: session.server.clone(),
                    error,
                });
            }
        }
    }

    // --- Declared enrollments with no session -----------------------------
    //
    // The declaration wants the row even without a session: the sign-in above
    // failed, or this pass may not sign in (`ah logout` runs one in-process).
    // A row with usable identity keeps running on it; one without carries the
    // reason, so `ah login status` explains the machine that is not enrolled.
    if ctx.accept_remote_tasks {
        for decl in &ctx.declared.entries {
            if store.find_for_url(&decl.url).is_some() {
                continue;
            }
            let Ok(name) = derive_name_from_server(&decl.url) else {
                continue;
            };
            if desired_names.contains(&name) {
                continue;
            }
            desired_names.push(name.clone());
            if registry.get(&name).is_some_and(|row| !row.is_daemon_owned()) {
                summary.operator_rows_untouched.push(name);
                continue;
            }
            if let Some(error) = declared_failures.get(&decl.url) {
                record_declared_failure(&mut registry, &mut summary, &name, &decl.url, error);
            } else if needs_mint(&ctx.paths, &name) {
                let error = format!(
                    "server '{}': waiting for the per-user daemon to sign in with the declared \
                     API key",
                    decl.catalog_name
                );
                record_declared_failure(&mut registry, &mut summary, &name, &decl.url, &error);
            } else if registry.get(&name).is_some() {
                summary.enrolled.push(name);
            }
        }
        // An entry that sets `enroll` but cannot be honoured: the diagnostic
        // goes on the row of the server it names, so it is not lost in a log.
        for error in &ctx.declared.errors {
            warn!(
                component = "ah-fleet-reconcile",
                error = %error.message,
                "a declared fleet enrollment is misconfigured"
            );
            let Some(url) = error.url.as_deref() else {
                summary.failures.push(ReconcileFailure {
                    name: String::new(),
                    server: String::new(),
                    error: error.message.clone(),
                });
                continue;
            };
            let Ok(name) = derive_name_from_server(url) else {
                continue;
            };
            if registry.get(&name).is_some_and(|row| !row.is_daemon_owned()) {
                continue;
            }
            if !desired_names.contains(&name) {
                desired_names.push(name.clone());
            }
            record_declared_failure(&mut registry, &mut summary, &name, url, &error.message);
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

    // A mint above can create a duplicate the first check could not see: a
    // second sign-in to a hub this host is already enrolled with learns the
    // executor it shares with the existing row only from the mint's answer.
    // The minted row holds the newest issuance, so the older row is parked now,
    // before the pool is handed both.
    for (name, keeper) in duplicate_auto_rows(&ctx.paths, &registry) {
        if parked.contains_key(&name) {
            continue;
        }
        park_duplicate(ctx, &mut registry, &name, &keeper);
        summary.enrolled.retain(|enrolled| enrolled != &name);
        summary.parked.push(name);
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
    summary.parked.sort();

    registry
        .save_atomic(&registry_path)
        .with_context(|| format!("save {}", registry_path.display()))?;

    Ok((summary, registry))
}

/// Sign in for every declared enrollment that needs it (Self-Hosted-Fleet.md
/// §3.2.1), returning the failures by server URL.
///
/// Runs only with exchange authority (the per-user daemon) and only while
/// `daemon.accept-remote-tasks` lets the machine contribute. A server an
/// operator row owns is skipped: the daemon has no authority there (§2.4.4).
async fn sign_in_declared(
    ctx: &FleetContext,
    registry: &EnrollmentRegistry,
    summary: &mut ReconcileSummary,
) -> std::collections::BTreeMap<String, String> {
    let mut failures = std::collections::BTreeMap::new();
    if !ctx.accept_remote_tasks || !ctx.declared.exchanges() {
        return failures;
    }
    for decl in &ctx.declared.entries {
        let Ok(name) = derive_name_from_server(&decl.url) else {
            continue;
        };
        if registry.get(&name).is_some_and(|row| !row.is_daemon_owned()) {
            continue;
        }
        let needs_token = needs_mint(&ctx.paths, &name);
        match ctx.declared.ensure_session(decl, &ctx.session_path, needs_token).await {
            Ok(true) => summary.signed_in.push(decl.url.clone()),
            Ok(false) => {}
            Err(error) => {
                warn!(
                    component = "ah-fleet-reconcile",
                    server = %decl.url,
                    error = %error,
                    "declared fleet enrollment could not sign in; recorded on the row"
                );
                failures.insert(decl.url.clone(), error);
            }
        }
    }
    failures
}

/// Record a declared enrollment's failure on its row and in the summary.
fn record_declared_failure(
    registry: &mut EnrollmentRegistry,
    summary: &mut ReconcileSummary,
    name: &str,
    server: &str,
    error: &str,
) {
    record_failure(registry, name, server, error);
    summary.failures.push(ReconcileFailure {
        name: name.to_string(),
        server: server.to_string(),
        error: ah_rest_api_contract::redaction::redact_secrets(error),
    });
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
    let identity_usable = identity_material_is_usable(&ctx.paths, name);
    if identity_usable || staged_capability_is_usable(&ctx.paths, name) {
        // A capability is staged and still redeemable, but an unusable SVID
        // sits beside it: an earlier pass (or an older build) minted over an
        // expired SVID without retiring it. Retire it now, or the connector
        // takes it for the redeemed identity and never redeems the capability.
        //
        // Only when both files are present. The connector redeems only when
        // no certificate is on disk, and while it does, the directory is
        // partly written (temp files, then the certificate, then the key), so
        // "no usable SVID" alone is also the connector's own mid-redeem state;
        // deleting then would destroy an SVID the server has just issued for a
        // single-use token. A complete, usable SVID beside a staged token (the
        // redeemed-but-not-yet-scrubbed window) is left alone as well.
        if has_identity_material(&ctx.paths, name) && !identity_usable {
            retire_superseded_identity(&ctx.paths, name)?;
        }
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
        clear_hold(&ctx.paths, name);
        return Ok(EnsureOutcome::Kept);
    }

    // The hub refused the last mint because another identity of this device
    // holds the enrollment, and nothing re-armed it since: asking again would
    // get the same 409 (§2.4.2). The refusal stays on the row.
    if let Some(executor_id) = active_hold(ctx, name) {
        return Err(anyhow::Error::new(RemintRefusal::EnrollmentHeld {
            executor_id,
        }));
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

    // First enrollment has no retry loop to fail closed out of — the next
    // reconciliation pass is the retry — so the classification is flattened
    // here. `RemintRefusal`'s `Display` still names the withholding policy, and
    // §2.4.2 wants that recorded on the row and surfaced by `ah login status`,
    // which is exactly what the caller does with this error.
    let mint = match mint_self_enroll_token(session, device_id.as_str(), &device_name).await {
        Ok(mint) => mint,
        Err(refusal) => {
            if let RemintRefusal::EnrollmentHeld { executor_id } = &refusal {
                record_hold(&ctx.paths, name, executor_id);
            }
            return Err(anyhow::Error::new(refusal));
        }
    };
    clear_hold(&ctx.paths, name);

    // We only get here when the stored SVID, if any, is unusable (expired,
    // unreadable or about to expire). It must not outlive the mint that
    // replaces it: the connector redeems the staged capability only when no
    // certificate is on disk, so a stale one left behind would be taken for
    // an already-redeemed identity and the enrollment would never reconnect.
    retire_superseded_identity(&ctx.paths, name)?;

    let bootstrap_path =
        stage_bootstrap_payload(ctx, name, &mint.executor_id, &mint.bootstrap_token)
            .context("stage the self-enroll bootstrap payload")?;

    let row = existing.unwrap_or_else(|| auto_row_skeleton(name, &session.server));
    registry.upsert(EnrollmentEntry {
        remote_server: session.server.clone(),
        fleet_url: Some(mint.fleet_url.clone()),
        // The bootstrap-redeeming path is the SPIFFE provider's: it redeems the
        // staged token at `POST /api/v1/executors/enroll`, writes the SVID, and
        // only then dials. Same code path `ah login --bootstrap-token`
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

/// Delete the SVID a freshly minted capability supersedes.
///
/// The daemon's two mint paths call this once the replacement capability is in
/// hand and before it is staged: the reconciler's (§2.4.2, when the stored SVID
/// has expired) and the revocation re-mint's (§2.4.1). The reconciler also calls
/// it when it finds a redeemable capability already staged beside an unusable
/// SVID. The order matters in both directions. Deleting before the mint would
/// strand a host whose mint then fails with nothing to reconnect with; staging
/// beside the old SVID makes the connector skip the redeem, because it redeems
/// only when no certificate is on disk (`production_connector`'s SPIFFE path).
///
/// Only the identity directory goes: `bootstrap.json` is its sibling and is
/// about to be rewritten, and the row's diagnostics live in the registry.
fn retire_superseded_identity(paths: &EnrollmentPaths, name: &str) -> Result<()> {
    let identity = identity_dir(paths, name);
    if identity.exists() {
        std::fs::remove_dir_all(&identity).with_context(|| {
            format!(
                "remove the superseded identity material {}",
                identity.display()
            )
        })?;
    }
    Ok(())
}

/// A fresh daemon-owned row for `name`, before identity is attached.
fn auto_row_skeleton(name: &str, server: &str) -> EnrollmentEntry {
    EnrollmentEntry::new(name, server).with_source(EnrollmentSource::Auto)
}

/// Record a per-row failure so `ah login status` can report it (§2.4.2).
///
/// When no row exists yet the failure still needs a home, so a bare auto row is
/// created to carry it. That row has no `bootstrap_source` and no identity
/// material, so [`row_is_connectable`] keeps it out of the connection pool: it
/// is a diagnostic, not an enrollment.
fn record_failure(registry: &mut EnrollmentRegistry, name: &str, server: &str, error: &str) {
    // A fleet's refusal may quote the credential it was sent, and the row is
    // shown by `ah login status` (specs/Fleet-Observability.md FOBS-AREQ4).
    let error = ah_rest_api_contract::redaction::redact_secrets(error);
    if let Some(row) = registry.get_mut(name) {
        // Defensive: `reconcile_once` already refuses to reach an operator row,
        // and this keeps that true even if a future caller forgets.
        if row.is_daemon_owned() {
            row.last_error = Some(error);
        }
        return;
    }
    let mut row = auto_row_skeleton(name, server);
    row.last_error = Some(error);
    registry.upsert(row);
}

/// The hub-side executor an auto row stands for: the executor id the hub
/// derived for this device (the redeemed or staged `bootstrap.json`'s
/// `vm_id`, Executor-Enrollment.md §3.7) at the fleet gateway it dials.
///
/// This is what two rows must not share. The hub keys executors by
/// `(organization, device)` (§2.4.1: "the mint is keyed by the stable
/// `device_id`"), not by the URL a session used, so two sessions for one hub
/// under two URLs (a renamed host, an IP and a name) mint the **same**
/// executor. Each holder's mint or renewal then supersedes the other's serial
/// (Identity-Lifetimes.md §2 rule 4), and both connecting fight over the one
/// gateway lease. The executor id is tenant-scoped, so two organizations on
/// one hub do not collide; the fleet URL keeps two hubs apart that would derive
/// the same id (two single-user hubs share the fixed owner organization).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HubExecutor {
    fleet_url: String,
    executor_id: String,
}

fn hub_executor(paths: &EnrollmentPaths, row: &EnrollmentEntry) -> Option<HubExecutor> {
    let fleet_url = row.fleet_url.as_deref()?.trim().trim_end_matches('/');
    if fleet_url.is_empty() {
        return None;
    }
    let raw = std::fs::read_to_string(bootstrap_source_path(paths, &row.name)).ok()?;
    let payload: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let executor_id = payload.get("vm_id")?.as_str()?.trim();
    if executor_id.is_empty() {
        return None;
    }
    Some(HubExecutor {
        fleet_url: fleet_url.to_ascii_lowercase(),
        executor_id: executor_id.to_string(),
    })
}

/// How recent the issuance a row holds is, for choosing which of two
/// duplicates stays live. Ordered: a row with nothing loses to one with an
/// SVID, an older SVID to a newer one, and every SVID to a capability staged
/// and not yet redeemed, which is about to become the newest issuance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum IssuanceRank {
    Nothing,
    Issued(chrono::DateTime<chrono::Utc>),
    Pending,
}

fn issuance_rank(paths: &EnrollmentPaths, name: &str) -> IssuanceRank {
    if staged_capability_is_usable(paths, name) {
        return IssuanceRank::Pending;
    }
    match svid_validity(&identity_dir(paths, name).join("cert.pem")) {
        Some((not_before, _)) => IssuanceRank::Issued(not_before),
        None => IssuanceRank::Nothing,
    }
}

/// The auto rows that duplicate another auto row's [`HubExecutor`], each
/// mapped to the row that stays live.
///
/// The row holding the newest issuance stays ([`IssuanceRank`]; ties go to the
/// first name in order, so the choice is stable). Identity-Lifetimes.md §2
/// rule 4 is why: only the newest issuance can be renewed once expired, so it
/// is the only holder that can stay enrolled without a mint, and a mint for any
/// other holder would supersede it in turn.
///
/// Stateless by design: it is recomputed from the registry and the files beside
/// it on every pass, so nothing records the decision and nothing can drift from
/// it. It stays stable because a parked row is never minted for, renewed or
/// redeemed ([`park_duplicate`] also withdraws any capability it had staged), so
/// its rank never rises, while the live row's only rises. When the live row
/// goes (`ah logout` for its URL), the parked row is no longer a duplicate and
/// enrolls as any other row does.
///
/// Operator rows are not considered: the daemon has no authority over them
/// (§2.4.4).
fn duplicate_auto_rows(
    paths: &EnrollmentPaths,
    registry: &EnrollmentRegistry,
) -> std::collections::BTreeMap<String, String> {
    let mut by_executor: std::collections::BTreeMap<HubExecutor, Vec<(IssuanceRank, &str)>> =
        std::collections::BTreeMap::new();
    for row in registry.enrollments.iter().filter(|row| row.is_daemon_owned()) {
        if let Some(executor) = hub_executor(paths, row) {
            by_executor
                .entry(executor)
                .or_default()
                .push((issuance_rank(paths, &row.name), row.name.as_str()));
        }
    }
    let mut parked = std::collections::BTreeMap::new();
    for holders in by_executor.into_values().filter(|holders| holders.len() > 1) {
        let Some(&(_, keeper)) = holders.iter().max_by(|(rank_a, name_a), (rank_b, name_b)| {
            rank_a.cmp(rank_b).then_with(|| name_b.cmp(name_a))
        }) else {
            continue;
        };
        for &(_, name) in &holders {
            if name != keeper {
                parked.insert(name.to_string(), keeper.to_string());
            }
        }
    }
    parked
}

/// Park `name`, a duplicate of `keeper` ([`duplicate_auto_rows`]): keep the row
/// and its identity, mint nothing, withdraw any capability it staged, and say
/// why on the row so `ah login status` shows it.
///
/// The row is kept rather than removed because its platform session still
/// exists: removing it would only have the next pass recreate and mint it.
/// The session is the user's to end, so the diagnostic names the command.
fn park_duplicate(ctx: &FleetContext, registry: &mut EnrollmentRegistry, name: &str, keeper: &str) {
    if let Err(err) = withdraw_staged_capability(&ctx.paths, name) {
        warn!(
            component = "ah-fleet-reconcile",
            enrollment = %name,
            error = %format!("{err:#}"),
            "could not withdraw the capability a parked duplicate enrollment staged"
        );
    }
    let keeper_server =
        registry.get(keeper).map(|row| row.remote_server.clone()).unwrap_or_default();
    let Some(row) = registry.get_mut(name).filter(|row| row.is_daemon_owned()) else {
        return;
    };
    let executor = hub_executor(&ctx.paths, row)
        .map(|executor| {
            format!(
                "executor {} at {}",
                executor.executor_id, executor.fleet_url
            )
        })
        .unwrap_or_else(|| "the same executor".to_string());
    // A declared row signs in again after a logout (Self-Hosted-Fleet.md
    // §3.2.1), so for it the remedy is the declaration or the other sign-in.
    let declared = ctx
        .declared
        .entries
        .iter()
        .any(|decl| derive_name_from_server(&decl.url).is_ok_and(|declared| declared == name));
    let remedy = if declared {
        format!(
            "This server is declared for enrollment, so signing out of it does not last: \
             remove its `enroll` declaration, or sign out of the other with \
             `ah logout --server {keeper_server}`."
        )
    } else {
        format!(
            "Remove the stale sign-in with `ah logout --server {}`.",
            row.remote_server
        )
    };
    let error = format!(
        "parked: duplicate of enrollment '{keeper}' ({keeper_server}); both sign-ins reach \
         {executor}, and only the newest issuance of an executor's identity can stay \
         connected. This enrollment neither mints nor connects while '{keeper}' exists. \
         {remedy}"
    );
    if row.last_error.as_deref() != Some(error.as_str()) {
        warn!(
            component = "ah-fleet-reconcile",
            enrollment = %name,
            duplicate_of = %keeper,
            "parked an automatic enrollment that duplicates another one's executor"
        );
    }
    row.last_error = Some(error);
}

/// Remove the unredeemed bootstrap token from `name`'s staged payload, keeping
/// the executor it names.
///
/// A parked row must not outrank the live one later: an unredeemed capability
/// ranks as the newest issuance ([`IssuanceRank::Pending`]). The token is
/// single-use and expires within fifteen minutes on the server, so dropping it
/// costs nothing; the `vm_id` stays because it is what identifies the row as a
/// duplicate.
fn withdraw_staged_capability(paths: &EnrollmentPaths, name: &str) -> Result<()> {
    let path = bootstrap_source_path(paths, name);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let mut payload: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    let Some(object) = payload.as_object_mut() else {
        return Ok(());
    };
    if object.remove("enrollment").is_none() {
        return Ok(());
    }
    write_bootstrap_payload(&paths.per_enrollment_dir(name), &path, &payload)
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

/// The wire code the self-enroll route returns when the verb is not available
/// to this caller (API.md §Executor Fleet). It is the one refusal a later
/// attempt cannot change, which is what makes it terminal rather than
/// rate-limited; see [`RemintRefusal`].
const SELF_ENROLL_FORBIDDEN: &str = "self_enroll_forbidden";

/// `POST {server}/api/v1/executors/self-enroll` with the platform session's
/// bearer token (§2.4.2 step 2).
///
/// Failures are classified rather than flattened: see [`RemintRefusal`] for why
/// "the tenant withholds this verb" must not be answered with the same
/// indefinite retry as "the network is down".
async fn mint_self_enroll_token(
    session: &SessionEntry,
    device_id: &str,
    device_name: &str,
) -> std::result::Result<MintedCapability, RemintRefusal> {
    let base = url::Url::parse(&session.server)
        .with_context(|| format!("platform session server is not a URL: {}", session.server))?;
    let url = base
        .join("/api/v1/executors/self-enroll")
        .context("build the self-enroll URL")?;

    let client = ah_rest_client::trust::client_builder(&session.server)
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
        // in `ah login status`, so carry the server's own words rather than
        // paraphrasing them.
        if let Some(refusal) =
            policy_denial(status, &body).or_else(|| enrollment_held(status, &body))
        {
            return Err(refusal);
        }
        return Err(RemintRefusal::Transient(anyhow::anyhow!(
            "self-enroll refused: HTTP {status}: {}",
            summarize(&body)
        )));
    }
    let minted: SelfEnrollResponse =
        serde_json::from_slice(&body).context("decode the self-enroll response")?;
    Ok(MintedCapability {
        executor_id: minted.executor_id,
        bootstrap_token: minted.bootstrap_token,
        fleet_url: minted.fleet_url,
    })
}

/// Classify a failed mint response as §2.4.5's terminal policy denial, or not.
///
/// Both halves of the test are load-bearing and neither is sufficient alone. The
/// status must be `403`, because `self_enroll_forbidden` is the code and a proxy
/// that rewrote the body would not rewrite the status; and the body's `error`
/// must be that code, because a 403 from an intermediary (an expired SSO
/// cookie, a WAF) says nothing about the tenant's policy and must stay
/// retryable. Anything else — 5xx, 429, 409, an unparseable body — is transient,
/// which is the direction that cannot strand a machine.
fn policy_denial(status: reqwest::StatusCode, body: &[u8]) -> Option<RemintRefusal> {
    if status != reqwest::StatusCode::FORBIDDEN {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(body).ok()?;
    if parsed.get("error").and_then(serde_json::Value::as_str)? != SELF_ENROLL_FORBIDDEN {
        return None;
    }
    let detail = parsed
        .get("detail")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    // `policy_name` is the server's own structured answer. A server too old to
    // send it still names the policy inside `detail`, so the diagnostic falls
    // back to the whole sentence rather than to nothing: §2.4.5 asks for a
    // diagnostic that names the policy, and the sentence does.
    let policy = parsed
        .get("policy_name")
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "unnamed (the server did not report one)".to_string());
    Some(RemintRefusal::PolicyDenied {
        policy,
        detail: if detail.is_empty() {
            summarize(body)
        } else {
            detail
        },
    })
}

/// The wire code of the self-enroll route's `409`: the hub holds a live
/// enrollment of this `(user, device_id)` (API.md § `POST
/// /api/v1/executors/self-enroll`, "Idempotency").
const ENROLLMENT_ALREADY_ACTIVE: &str = "enrollment_already_active";

/// Classify a failed mint response as "another identity of this device holds
/// the enrollment" (Executor-Enrollment.md §2.4.2, "A device whose enrollment
/// is held elsewhere"), or not.
///
/// As for [`policy_denial`], both the status and the body's `error` must say
/// so: a 409 from anything else is not evidence that the hub holds this
/// device, and stays retryable.
fn enrollment_held(status: reqwest::StatusCode, body: &[u8]) -> Option<RemintRefusal> {
    if status != reqwest::StatusCode::CONFLICT {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(body).ok()?;
    if parsed.get("error").and_then(serde_json::Value::as_str)? != ENROLLMENT_ALREADY_ACTIVE {
        return None;
    }
    let executor_id = parsed
        .get("executor_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .unwrap_or("(the hub did not name it)")
        .to_string();
    Some(RemintRefusal::EnrollmentHeld { executor_id })
}

/// How long a hold stands without a sign-in or a daemon start: after it, a
/// pass asks the hub once more. The other identity may have gone by then (the
/// presence reaper revokes an executor that stays away, Executor-Enrollment.md
/// §2.4.2), so a device recovers on its own, at one request an hour instead of
/// one a minute.
const HOLD_RETRY_AFTER: Duration = Duration::from_secs(60 * 60);

/// When this process started, as far as the hold rule is concerned: the first
/// time it built a [`FleetContext`] or read a hold. A daemon start is a new
/// process, so a hold recorded by an earlier daemon is older than this.
fn process_started() -> std::time::SystemTime {
    static STARTED: std::sync::OnceLock<std::time::SystemTime> = std::sync::OnceLock::new();
    *STARTED.get_or_init(std::time::SystemTime::now)
}

/// A refusal recorded for one enrollment: the hub said another identity of
/// this device holds the enrollment (`$STATE/<name>/held.json`).
#[derive(Debug, Serialize, Deserialize)]
struct EnrollmentHold {
    executor_id: String,
    /// Milliseconds since the Unix epoch: finer than the session store's
    /// modification time needs, so a sign-in just before the hold is not
    /// taken for one after it.
    since_unix_ms: u64,
}

fn hold_path(paths: &EnrollmentPaths, name: &str) -> PathBuf {
    paths.per_enrollment_dir(name).join("held.json")
}

/// Record that the hub refused to mint for `name` because `executor_id` holds
/// this device. Best-effort: a hold that cannot be written costs only a mint
/// per pass, as before.
fn record_hold(paths: &EnrollmentPaths, name: &str, executor_id: &str) {
    let since_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default();
    let hold = EnrollmentHold {
        executor_id: executor_id.to_string(),
        since_unix_ms,
    };
    let path = hold_path(paths, name);
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, serde_json::to_vec(&hold).unwrap_or_default()));
    if let Err(error) = written {
        warn!(
            component = "ah-fleet-reconcile",
            enrollment = %name,
            error = %error,
            "could not record that this device's enrollment is held elsewhere"
        );
    }
}

fn clear_hold(paths: &EnrollmentPaths, name: &str) {
    let _ = std::fs::remove_file(hold_path(paths, name));
}

/// The executor holding `name`'s enrollment, while the hold stands: until a
/// sign-in rewrites the session store, a new process (a daemon start)
/// reconciles, or [`HOLD_RETRY_AFTER`] passes. The daemon's own passes and the declared loop run in the process
/// that recorded the hold, so they do not mint again; each would get the same
/// 409 (Executor-Enrollment.md §2.4.2). A token refresh that rewrites the
/// session store also re-arms, at most once per refresh.
fn active_hold(ctx: &FleetContext, name: &str) -> Option<String> {
    let started = process_started();
    let bytes = std::fs::read(hold_path(&ctx.paths, name)).ok()?;
    let hold: EnrollmentHold = serde_json::from_slice(&bytes).ok()?;
    let since = std::time::UNIX_EPOCH + Duration::from_millis(hold.since_unix_ms);
    let session_written = std::fs::metadata(&ctx.session_path)
        .and_then(|metadata| metadata.modified())
        .ok();
    let expired = since.elapsed().is_ok_and(|elapsed| elapsed >= HOLD_RETRY_AFTER);
    let rearmed =
        expired || since < started || session_written.is_some_and(|written| written > since);
    (!rearmed).then_some(hold.executor_id)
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
/// Same shape `ah login --bootstrap-token` writes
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
    let dir = ctx.paths.per_enrollment_dir(name);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 {}", dir.display()))?;
    }

    let path = bootstrap_source_path(&ctx.paths, name);
    let payload = serde_json::json!({
        "vm_id": executor_id,
        "enrollment": { "token": token },
    });
    write_bootstrap_payload(&dir, &path, &payload)?;
    Ok(path)
}

/// Write `payload` to `path` (inside `dir`) as mode 0600, through a temp file
/// and a rename, so a racing connector never sees a partial payload.
fn write_bootstrap_payload(
    dir: &std::path::Path,
    path: &std::path::Path,
    payload: &serde_json::Value,
) -> Result<()> {
    use std::io::Write as _;

    let tmp = dir.join(format!(".bootstrap.json.{}.tmp", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    serde_json::to_writer(&mut file, payload).context("serialize the bootstrap payload")?;
    file.write_all(b"\n").context("finish the bootstrap payload")?;
    file.sync_all().context("sync the bootstrap payload")?;
    drop(file);
    std::fs::rename(&tmp, path)
        .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

/// The auto rows a reconciled registry wants connection loops for.
///
/// Operator rows are excluded because the per-user daemon does not own them:
/// they belong to `ah server enrollment-agent`, the §2.3 per-host multiplexer
/// an operator installs. Rows with no identity material are excluded because
/// they exist only to carry a diagnostic, and rows parked as duplicates of
/// another row's executor ([`duplicate_auto_rows`]) because running them is the
/// lease ping-pong parking exists to stop.
fn connectable_auto_rows(ctx: &FleetContext, registry: &EnrollmentRegistry) -> EnrollmentRegistry {
    // Recomputed rather than passed in from the pass: it is a pure function of
    // the registry and the files beside it, which the pass has just saved, and
    // this keeps "parked rows are never run" true of every caller.
    let parked = duplicate_auto_rows(&ctx.paths, registry);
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
            .filter(|row| {
                row.is_daemon_owned()
                    && row_is_connectable(&ctx.paths, row)
                    && !parked.contains_key(&row.name)
            })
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
    // Self-Hosted-Fleet.md §3.2.2: every pass of the daemon also runs the
    // declared vault join, after the sign-in above has had its chance to
    // store a session. On a task of its own, so that a poke from an `ah`
    // command is not held up by the relay or the pull; its passes serialize
    // on their own lock, and a host that settled as a device skips it.
    let summary = reconcile_never_failing_inner(ctx, pool).await;
    if ctx.declared.exchanges() && ctx.declared.declares_vault_join() {
        let declared = ctx.declared.clone();
        tokio::spawn(async move {
            declared.run_vault_join(true).await;
        });
    }
    summary
}

async fn reconcile_never_failing_inner(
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

// =============================================================================
// M3: revocation recovery (Executor-Enrollment.md §2.4.1 "long absence")
// =============================================================================

/// The per-user daemon's implementation of the connection pool's
/// [`RevocationRecovery`] hook.
///
/// It is installed on exactly one pool — the per-user daemon's, which owns the
/// `auto` rows (§2.4.4) — because re-minting requires the two things only that
/// process has: the user's platform session, and the authority over the row.
/// `ah server enrollment-agent` installs none, so an operator row whose SVID an
/// administrator revoked stays revoked, which is what revoking it meant.
///
/// [`RevocationRecovery`]: crate::server::enrollment_pool::RevocationRecovery
pub struct SelfEnrollRecovery {
    ctx: FleetContext,
}

impl SelfEnrollRecovery {
    pub fn new(ctx: FleetContext) -> Self {
        Self { ctx }
    }
}

#[async_trait::async_trait]
impl crate::server::enrollment_pool::RevocationRecovery for SelfEnrollRecovery {
    async fn remint(
        &self,
        entry: &EnrollmentEntry,
    ) -> std::result::Result<EnrollmentEntry, RemintRefusal> {
        remint_auto_enrollment(&self.ctx, &entry.name).await
    }
}

/// Re-run the §2.4.2 self-enroll mint for one daemon-owned row whose SVID the
/// server has refused, and leave the enrollment ready to redeem.
///
/// §2.4.1: "the daemon notices the revocation on reconnect, transparently
/// re-runs the §2.4.2 self-enroll mint, and gets a fresh SVID. Because the mint
/// is keyed by the stable `device_id`, the server binds the new SVID to the
/// **same executor row** — the machine reappears as itself, not as a second
/// fleet entry, and its history is continuous."
///
/// Everything that makes the executor id stable already exists: the device id is
/// derived from the host (§2.4.3) and the mint derives the executor id from it,
/// so this function does not choose an identity — it asks for the same one
/// again. That is why it reuses [`mint_self_enroll_token`] and
/// [`stage_bootstrap_payload`] rather than a parallel path: a second staging
/// routine could drift from the connector's expectations, and then "the machine
/// reappears as itself" would hold only on the path that happened to be tested.
///
/// The order is chosen so a failure cannot leave the host worse off than it
/// started: the mint runs **first**, and the refused identity material is
/// deleted only once a replacement capability is in hand. A crash after the
/// deletion but before staging leaves neither, and the next reconciliation
/// pass mints again; a crash after staging leaves a staged, unredeemed
/// capability, which the next pass recognizes (`staged_capability_is_usable`)
/// rather than minting over.
async fn remint_auto_enrollment(
    ctx: &FleetContext,
    name: &str,
) -> std::result::Result<EnrollmentEntry, RemintRefusal> {
    let registry_path = ctx.paths.registry_path();

    // Same lock the reconciler and `ah login --bootstrap-token-file` take: a re-mint is a
    // read-modify-write of the whole registry and must not interleave with one.
    let lock_path = registry_path.clone();
    let _lock = tokio::task::spawn_blocking(move || RegistryLock::acquire(&lock_path))
        .await
        .context("join enrollment-registry lock acquisition")?
        .context("acquire the enrollment-registry lock")?;

    let mut registry = EnrollmentRegistry::load_or_default(&registry_path)
        .with_context(|| format!("load {}", registry_path.display()))?;

    let row = registry
        .get(name)
        .cloned()
        .with_context(|| format!("enrollment '{name}' is no longer in the registry"))?;
    // §2.4.4, restated where it can actually be violated: the daemon has no
    // authority over a row a human asserted, and that includes re-minting its
    // identity. An operator row reaching here would mean the ownership split
    // leaked, so it is refused rather than repaired.
    if !row.is_daemon_owned() {
        return Err(RemintRefusal::Transient(anyhow::anyhow!(
            "enrollment '{name}' is operator-owned; the daemon must not re-mint its identity"
        )));
    }
    // A parked duplicate must not mint: its new SVID would supersede the live
    // row's. The pool stops running a row once a pass parks it, so this only
    // closes the window between a pass and the pool's reload.
    if let Some(keeper) = duplicate_auto_rows(&ctx.paths, &registry).get(name) {
        return Err(RemintRefusal::Transient(anyhow::anyhow!(
            "enrollment '{name}' duplicates '{keeper}', which holds the same executor; \
             it is parked and will not re-mint"
        )));
    }

    // A declared enrollment signs in again when it has to (Self-Hosted-Fleet.md
    // §3.2.1): this is about to mint, so the session must hold a usable token.
    // A failure here is left to the mint below to report, with the session
    // that is there.
    if let Some(decl) = ctx
        .declared
        .entries
        .iter()
        .find(|decl| derive_name_from_server(&decl.url).is_ok_and(|derived| derived == name))
    {
        if let Err(error) = ctx.declared.ensure_session(decl, &ctx.session_path, true).await {
            warn!(
                component = "ah-fleet-reconcile",
                enrollment = %name,
                error = %error,
                "declared fleet enrollment could not sign in before its re-mint"
            );
        }
    }

    let store = SessionStore::load(&ctx.session_path)
        .with_context(|| format!("load platform session store {}", ctx.session_path.display()))?;
    let session = store
        .entries()
        .find(|session| {
            derive_name_from_server(&session.server).is_ok_and(|derived| derived == name)
        })
        .cloned()
        .with_context(|| {
            format!(
                "no platform session for enrollment '{name}'; sign in again before this host \
                 can re-enroll"
            )
        })?;

    let device_id = ah_device_id::DeviceIdentity::for_host(&ctx.paths.state_dir)
        .context("derive this host's device identity")?
        .resolve()
        .context("resolve this host's device id")?;
    let device_name = session
        .device_name
        .clone()
        .unwrap_or_else(|| ah_device_id::resolve_device_name(None));

    // A hold that stands is answered without asking the hub (§2.4.2).
    let held =
        active_hold(ctx, name).map(|executor_id| RemintRefusal::EnrollmentHeld { executor_id });

    // NOT wrapped in a `context`: doing so would flatten the refusal into an
    // opaque `anyhow::Error` and the episode would retry a policy denial
    // forever, which is the exact failure §2.4.5 names.
    let minted = match held {
        Some(refusal) => Err(refusal),
        None => mint_self_enroll_token(&session, device_id.as_str(), &device_name).await,
    };
    let mint = match minted {
        Ok(mint) => mint,
        Err(refusal) => {
            if let RemintRefusal::EnrollmentHeld { executor_id } = &refusal {
                record_hold(&ctx.paths, name, executor_id);
            }
            // The diagnostic belongs on the row as well as in the runtime
            // status: the row survives the daemon that observed the refusal, so
            // `ah login status` can still explain a machine that is not
            // enrolled after a restart. The registry lock is already held.
            record_failure(
                &mut registry,
                name,
                &row.remote_server,
                &refusal.to_string(),
            );
            registry
                .save_atomic(&registry_path)
                .with_context(|| format!("save {}", registry_path.display()))?;
            return Err(refusal);
        }
    };

    // The replacement capability is in hand, so the refused material can go.
    clear_hold(&ctx.paths, name);
    retire_superseded_identity(&ctx.paths, name)?;

    let bootstrap_path =
        stage_bootstrap_payload(ctx, name, &mint.executor_id, &mint.bootstrap_token)
            .context("stage the replacement self-enroll bootstrap payload")?;

    let updated = EnrollmentEntry {
        remote_server: session.server.clone(),
        fleet_url: Some(mint.fleet_url.clone()),
        identity_provider: IdentityProviderKind::Spiffe,
        bootstrap_source: Some(bootstrap_path),
        state: EnrollmentState::Active,
        source: EnrollmentSource::Auto,
        last_error: None,
        ..row
    };
    registry.upsert(updated.clone());
    registry
        .save_atomic(&registry_path)
        .with_context(|| format!("save {}", registry_path.display()))?;

    info!(
        component = "ah-fleet-reconcile",
        enrollment = %name,
        executor_id = %mint.executor_id,
        fleet_url = %mint.fleet_url,
        "re-minted this device's self-enroll capability after the server refused its SVID"
    );
    Ok(updated)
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
            // The observer recipe: a live daemon is poked as it is, whatever
            // build it runs, and one is spawned (with the same recipe every
            // on-demand client uses) only when none answers. The strict recipe
            // would replace a daemon of another build, which ends the sessions
            // it runs (Auto-Daemonization.md § "Graceful shutdown"); `ah
            // login` and `ah server remote-tasks` only have to signal it
            // (§ "Automatic fleet enrollment", step 2), and the reconcile they
            // ask for reads the shared login store.
            let opts = crate::rest_cli::observer_local_daemon_ensure_options()
                .context("resolve the local daemon's control socket")?;
            crate::daemon::launchd_start::ensure_daemon_running(opts)
                .await
                .context("reach the per-user daemon's control socket")?
        }
        DaemonSpawn::Never => match connect_running_daemon().await? {
            Some(stream) => stream,
            None => return Ok(None),
        },
    };
    let summary = ah_server::rpc::client::reconcile_fleet_on_stream(&mut stream)
        .await
        .map_err(|err| anyhow::anyhow!("{err}"))
        .context("ask the daemon to reconcile the fleet")?;
    Ok(Some(summary))
}

/// Connect to the per-user daemon's control socket if one is running, and
/// never start one.
///
/// Connects by path rather than through `ensure_daemon_running`, which would
/// fork a daemon when none answers: signing out, and reading status, must never
/// bring one up. `Ok(None)` is "no daemon is running".
async fn connect_running_daemon() -> Result<Option<ah_ipc::BoxedIpcStream>> {
    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    let control_sock = match crate::daemon::read_pid_file_opt(&pid_file_path) {
        Ok(Some(pid)) if crate::daemon::is_pid_alive(pid.pid) => pid.control_sock,
        _ => return Ok(None),
    };
    match ah_ipc::connect(&control_sock).await {
        Ok(stream) => Ok(Some(Box::new(stream) as ah_ipc::BoxedIpcStream)),
        // The daemon exited between reading its PID file and dialing it. That
        // is the "no daemon running" case, not an error.
        Err(err) => {
            tracing::debug!(
                component = "ah-fleet-reconcile",
                socket = %control_sock.display(),
                error = %err,
                "no daemon answered the control socket"
            );
            Ok(None)
        }
    }
}

/// How long `ah login status` waits for the per-user daemon's answer. A daemon
/// that accepted the connection and then never replies (a wedged one, or one
/// predating the request that neither answers nor closes) must not hang the
/// status command: its rows are then reported from the registry.
const DAEMON_STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// The per-user daemon's own fleet enrollments — the `auto` rows it runs — as
/// it reports them over `GetFleetEnrollments` (Fleet-Observability.md §4.2:
/// "Automatic enrollments are answered by the daemon that owns them").
///
/// `Ok(None)` when no daemon is running. An `Err` is a daemon that is running
/// and could not answer (it predates the request, has no fleet pool, or timed
/// out); callers report its rows from the registry instead.
pub async fn daemon_fleet_enrollments()
-> Result<Option<Vec<crate::enroll::control_protocol::EnrollmentStatus>>> {
    let Some(mut stream) = connect_running_daemon().await? else {
        return Ok(None);
    };
    let answer = tokio::time::timeout(
        DAEMON_STATUS_TIMEOUT,
        ah_server::rpc::client::fleet_enrollments_on_stream(&mut stream),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the daemon did not answer within {DAEMON_STATUS_TIMEOUT:?}"))?
    .map_err(|err| anyhow::anyhow!("{err}"))
    .context("ask the daemon for its fleet enrollments")?;
    let rows = serde_json::from_value(answer).context("decode the daemon's enrollment rows")?;
    Ok(Some(rows))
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
    use crate::enroll::paths::EnrollmentPaths;
    use crate::server::enrollment_pool::RemintRefusal;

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

        /// Path + size, for quoting in an assertion message so a failure is one
        /// `cat` away without flooding the console.
        fn context(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", self.path.display())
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

    /// Write a leaf certificate expiring on `not_after` (`(year, month, day)`,
    /// midnight UTC) into the directory the production connector writes a
    /// redeemed SVID to.
    ///
    /// Real rcgen output rather than a placeholder, because the function under
    /// test parses the certificate: a stub would be rejected for being
    /// unparseable and the test would pass for the wrong reason.
    ///
    /// Day granularity because that is what `rcgen::date_time_ymd` offers
    /// without pulling `time` into this crate, and it is enough: the contract
    /// being pinned is "expired material is not usable", not the exact width of
    /// [`super::SVID_EXPIRY_MARGIN`].
    fn stage_svid(paths: &EnrollmentPaths, name: &str, not_after: (i32, u8, u8)) {
        use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};

        let dir = super::identity_dir(paths, name);
        std::fs::create_dir_all(&dir).expect("create identity dir");

        let (year, month, day) = not_after;
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("leaf params");
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, name);
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(year, month, day);
        let key = KeyPair::generate().expect("leaf key");
        let cert = params.self_signed(&key).expect("self-signed leaf");

        std::fs::write(dir.join("cert.pem"), cert.pem()).expect("write cert.pem");
        std::fs::write(dir.join("key.pem"), key.serialize_pem()).expect("write key.pem");
    }

    /// Fleet Connect M3 regression test for the SVID-expiry half of §2.4.2
    /// step 4 ("a **still-valid** SVID is present, so skip the mint").
    ///
    /// M2 answered this question by counting files, which left a machine that
    /// slept past its SVID's lifetime unable to recover on its own: it would
    /// wake, skip the mint because two files existed, fail the TLS handshake
    /// with an expired certificate, and back off forever. The presence-only
    /// answer is still right for *revocation* — that is a server-side decision
    /// this host cannot observe without asking — which is why
    /// [`super::has_identity_material`] survives as its own function; it is
    /// wrong for expiry, which is written on the certificate the daemon holds.
    ///
    /// The three cases below are the whole contract: a live certificate is
    /// usable, one inside (or past) the [`super::SVID_EXPIRY_MARGIN`] is not,
    /// and one that cannot be parsed at all is not — the last failing *toward*
    /// minting a replacement, because the cost of being wrong that way is one
    /// rate-limited mint and the cost of being wrong the other way is a machine
    /// that never rejoins the fleet.
    #[test]
    #[serial_test::parallel(env)]
    fn identity_material_is_usable_reads_the_certificate_rather_than_counting_files() {
        let mut log = TestLog::new("identity_material_is_usable_reads_the_certificate");
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = EnrollmentPaths {
            state_dir: tmp.path().join("state"),
            control_socket: tmp.path().join("enroll.sock"),
        };

        // A certificate with years of life left: present, valid, skip the mint.
        stage_svid(&paths, "live", (2400, 1, 1));
        log.record("staged a certificate valid until 2400-01-01");
        assert!(
            super::identity_material_is_usable(&paths, "live"),
            "a certificate with useful life left must be reconnected with rather \
             than re-minted over; {}",
            log.context()
        );

        // Expired years ago. `has_identity_material` still says yes — that is
        // exactly the M2 behaviour this test exists to keep from coming back.
        stage_svid(&paths, "expired", (2021, 1, 1));
        log.record("staged a certificate that expired on 2021-01-01");
        assert!(
            super::has_identity_material(&paths, "expired"),
            "premise: both files are on disk, so a presence-only check would skip \
             the mint here; {}",
            log.context()
        );
        assert!(
            !super::identity_material_is_usable(&paths, "expired"),
            "an expired SVID is refused by the TLS stack itself, so treating it as \
             'identity present, skip the mint' strands the machine; {}",
            log.context()
        );

        // The margin is what keeps the daemon from handing the connector a
        // certificate that expires during the handshake it is about to start.
        // Small enough not to re-mint over useful life, large enough to cover
        // one connect attempt.
        assert!(
            super::SVID_EXPIRY_MARGIN >= chrono::TimeDelta::seconds(30)
                && super::SVID_EXPIRY_MARGIN <= chrono::TimeDelta::minutes(5),
            "the expiry margin ({:?}) must cover a handshake without re-minting \
             over useful life; {}",
            super::SVID_EXPIRY_MARGIN,
            log.context()
        );

        // Unparseable: fail toward minting a fresh, usable one.
        let garbage = super::identity_dir(&paths, "garbage");
        std::fs::create_dir_all(&garbage).expect("create identity dir");
        std::fs::write(
            garbage.join("cert.pem"),
            b"-----BEGIN CERTIFICATE-----\nnope\n",
        )
        .expect("write cert.pem");
        std::fs::write(garbage.join("key.pem"), b"nope").expect("write key.pem");
        log.record("staged an unparseable certificate");
        assert!(
            !super::identity_material_is_usable(&paths, "garbage"),
            "an unreadable certificate must be treated as unusable, not as usable; {}",
            log.context()
        );
    }

    /// Fleet Connect M3 regression test for the §2.4.5 classifier.
    ///
    /// Only the tenant's OWN refusal is terminal. `policy_denial` decides
    /// whether a failed mint ends the recovery episode, so both of its mistakes
    /// are expensive in opposite directions: calling a transient failure
    /// terminal strands a machine that a retry would have recovered, and calling
    /// the tenant's refusal transient restores the indefinite 60 s-cap retry
    /// loop §2.4.5 exists to stop. Every arm below is one of those mistakes.
    #[test]
    #[serial_test::parallel(env)]
    fn policy_denial_classifies_only_the_tenants_own_refusal_as_terminal() {
        use reqwest::StatusCode;

        let forbidden = br#"{"error":"self_enroll_forbidden","detail":"organization policy `no-laptops` (version 3) withholds executor.self_enroll for this organization","policy_name":"no-laptops"}"#;

        match super::policy_denial(StatusCode::FORBIDDEN, forbidden) {
            Some(RemintRefusal::PolicyDenied { policy, detail }) => {
                assert_eq!(policy, "no-laptops");
                assert!(
                    detail.contains("withholds executor.self_enroll"),
                    "the server's own words must be carried verbatim, got: {detail}"
                );
            }
            other => panic!("a 403 self_enroll_forbidden is the terminal case, got {other:?}"),
        }

        // A server too old to send the field still names the policy in its
        // sentence, so the diagnostic degrades rather than disappearing.
        let no_field = br#"{"error":"self_enroll_forbidden","detail":"organization policy `no-laptops` withholds executor.self_enroll"}"#;
        match super::policy_denial(StatusCode::FORBIDDEN, no_field) {
            Some(RemintRefusal::PolicyDenied { detail, .. }) => assert!(
                detail.contains("no-laptops"),
                "the fallback diagnostic must still name the policy, got: {detail}"
            ),
            other => panic!("the missing field must not make the refusal transient, got {other:?}"),
        }

        // A 403 that is NOT this route's refusal says nothing about the
        // tenant's policy — an expired SSO cookie, a WAF, a misrouted proxy —
        // and must stay retryable.
        assert!(
            super::policy_denial(
                StatusCode::FORBIDDEN,
                br#"{"error":"forbidden","detail":"access denied by gateway"}"#
            )
            .is_none(),
            "a 403 from an intermediary must not be treated as the tenant's decision"
        );
        assert!(
            super::policy_denial(StatusCode::FORBIDDEN, b"<html>403 Forbidden</html>").is_none(),
            "an unparseable body is not evidence of a policy decision"
        );

        // …and neither is anything a later attempt could plausibly fix.
        for status in [
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::CONFLICT,
            StatusCode::UNAUTHORIZED,
        ] {
            assert!(
                super::policy_denial(status, forbidden).is_none(),
                "only a 403 carries this route's policy refusal; {status} must stay transient"
            );
        }
    }

    /// A `409 enrollment_already_active` names the executor that holds this
    /// device and is terminal (§2.4.2); a 409 with any other body, and the
    /// same body under another status, stay transient.
    #[test]
    #[serial_test::parallel(env)]
    fn a_held_enrollment_is_classified_terminal_naming_the_executor() {
        use reqwest::StatusCode;

        let held = br#"{"error":"enrollment_already_active","detail":"an enrollment of this device is active","executor_id":"exec-7f3a"}"#;
        match super::enrollment_held(StatusCode::CONFLICT, held) {
            Some(RemintRefusal::EnrollmentHeld { executor_id }) => {
                assert_eq!(executor_id, "exec-7f3a");
            }
            other => panic!("a 409 enrollment_already_active is terminal, got {other:?}"),
        }
        let rendered = super::enrollment_held(StatusCode::CONFLICT, held)
            .map(|refusal| refusal.to_string())
            .unwrap_or_default();
        assert!(
            rendered.contains("exec-7f3a") && rendered.contains("revoke"),
            "the diagnostic names the executor and the remedy: {rendered}"
        );
        assert!(
            super::enrollment_held(StatusCode::CONFLICT, br#"{"error":"conflict"}"#).is_none(),
            "another 409 says nothing about this device's enrollment"
        );
        for status in [StatusCode::FORBIDDEN, StatusCode::INTERNAL_SERVER_ERROR] {
            assert!(
                super::enrollment_held(status, held).is_none(),
                "only a 409 carries this refusal; {status} must stay transient"
            );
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
            operations_config: None,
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
    #[serial_test::parallel(env)]
    async fn test_daemon_pool_honors_operator_state_dir() {
        let mut log = TestLog::new("test_daemon_pool_honors_operator_state_dir");

        let operator_state = tempfile::TempDir::new().expect("create operator state dir");
        let credentials = tempfile::TempDir::new().expect("create credentials dir");

        // The one thing an operator who relocated the state directory declares.
        let resolved_json = serde_json::json!({
            "enrollment": { "state-dir": operator_state.path().to_string_lossy() }
        });

        // Stage the operator's own registry there, the way
        // `ah login --state-dir <dir> --bootstrap-token-file <PATH>` would have.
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

    /// A fleet's refusal is stored in the registry row that `ah login
    /// status` shows; text quoting a credential is kept scrubbed
    /// (specs/Fleet-Observability.md FOBS-AREQ4).
    #[test]
    fn a_recorded_failure_quoting_a_token_is_scrubbed() {
        let mut registry = EnrollmentRegistry::default();
        super::record_failure(
            &mut registry,
            "fleet-a",
            "https://fleet.invalid",
            "the fleet refused ahps_canary-0123456789",
        );
        let stored = registry
            .get("fleet-a")
            .and_then(|row| row.last_error.clone())
            .expect("the failure is recorded");
        assert!(stored.starts_with("the fleet refused "), "{stored}");
        assert!(!stored.contains("ahps_"), "{stored}");
    }
}
