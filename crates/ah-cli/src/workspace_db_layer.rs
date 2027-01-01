// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **DB workspace configuration layer** of client-side resolution
//! (`specs/Configuration.md` §"Database Configuration Source" → "Merge
//! integration"; `specs/Workspace-Repositories.md` §"Configuration source and
//! precedence"; campaign milestone WA1).
//!
//! An enrolled workspace's DB workspace layer is keyed by its `ws_<ULID>`
//! identity — never by the catalog's internal integer id or by a path — and
//! merges at [`Scope::DbWorkspace`]: above the User scope and the workspace
//! file, below the repository scopes. It is the whole configuration of a
//! `db-only` source, which has no workspace file.
//!
//! # Where the layer comes from
//!
//! Exactly one place, the server sessions of this resolution would run on:
//!
//! - **No server configured** (the local, single-user deployment): this
//!   machine's database, which the local server shares.
//! - **A server the invoking user named** (`--api-base-url`,
//!   `AH_REMOTE_SERVER`, the user's configuration, or a workspace file at its
//!   enrolled revision): that server, through
//!   `GET /api/v1/workspaces/{id}/configuration`. Its answer also carries the
//!   catalog entry, and this machine's enrollment record is brought in line
//!   with it before the workspace file's trust is decided — so an unenrollment
//!   made from another machine reaches this one at its next resolution.
//! - **A server named only by the checkout's own configuration**: not asked,
//!   and no layer is merged. A DB layer carries the configured trust tier, and
//!   the server answering for it could vouch for any revision (the rule
//!   `ah workspace enroll`, `register`, `unenroll` and `show` follow).
//!
//! A provisional identity is not registered with any server, so its layer is
//! the local database's even when a server is configured. A layer that cannot
//! be read is reported (once per process) and contributes nothing.
//!
//! # An unreachable server
//!
//! The read runs at the start of every command, so a server that drops packets
//! must not make every command wait. Connecting is bounded by
//! [`CONNECT_TIMEOUT`] and the whole read by [`FETCH_TIMEOUT`]. A server that
//! could not be reached (no connection, no answer in time, or a 5xx) starts a
//! backoff: for [`crate::workspace_db_layer_cache::BACKOFF`] no command asks it
//! again. Meanwhile, and on the failed read itself, the layer is this
//! machine's kept copy of that server's last answer for the workspace, merged
//! and reported as **stale**; with no kept answer nothing is merged. The kept
//! answer is used only while this machine's enrollment record is in force and
//! within [`crate::workspace_db_layer_cache::MAX_STALENESS`] of its
//! confirmation (`stand_in`). A stale answer never touches the enrollment
//! record. The kept answer is dropped when
//! the server answers that it has no such workspace for the caller's team
//! ([`crate::workspace_db_layer_cache`]).
//!
//! The selection runs after a first resolution without any DB workspace layer,
//! because which server applies is itself configuration.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use ah_config_types::sandbox_profiles::BindingSource;
use ah_core::workspace::WorkspaceIdKind;
use ah_local_db::{ConfigFragmentsStore, DEFAULT_TENANT_ID, Database, FragmentScope};
use ah_rest_api_contract::WorkspaceConfiguration;
use anyhow::{Context as _, Result};
use config_core::{InjectedLayer, Scope};

use crate::config::{ConfigResult, WorkspaceResolution};
use crate::rest_cli::{RestTargetArgs, TargetEndpoint, resolve_target_endpoint};
use crate::workspace_db_layer_cache::{
    self as layer_cache, CachedFragment, LayerCache, render_time,
};
use crate::workspace_enrollment as enrollment;

/// How long a server may take to answer for the layer. A healthy server
/// answers this small read in milliseconds, so the bound leaves it ample room;
/// a server that does not answer costs one command this long and then starts
/// a backoff (see the module documentation), so it is paid once per backoff
/// window, not by every command. A read that times out leaves this machine's
/// enrollment record as it was.
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// How long connecting to the server may take: an address that silently drops
/// packets would otherwise hold the connection attempt until the read's whole
/// [`FETCH_TIMEOUT`]. A reachable server completes the TCP handshake in one
/// round trip.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

/// Where a resolution's DB workspace layer came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbLayerSource {
    /// This machine's database.
    LocalDatabase(PathBuf),
    /// A server, by base URL.
    Server(String),
}

/// What came of reading the layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbLayerOutcome {
    /// Read; the names of the fragments merged (none is a valid answer).
    Loaded(Vec<String>),
    /// The server could not be reached, so this machine's kept copy of its
    /// last answer was merged instead: the fragments' names, when the server
    /// last gave that answer, and why it was not asked or did not answer.
    Stale {
        fragments: Vec<String>,
        confirmed_at: String,
        reason: String,
    },
    /// Deliberately not read, and why.
    NotRead(String),
    /// Could not be read, and why. Nothing was merged.
    Failed(String),
}

/// A resolution's DB workspace layer, for `ah config --explain` and
/// `ah workspace show`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbWorkspaceLayer {
    /// The workspace identity the layer is keyed by.
    pub workspace_id: String,
    pub source: DbLayerSource,
    pub outcome: DbLayerOutcome,
    /// Whether this machine's enrollment record could not be brought in line
    /// with the server's answer. The workspace file may then have loaded as
    /// untrusted, without the pins it has at its enrolled revision.
    pub enrollment_unread: bool,
}

impl DbWorkspaceLayer {
    /// Where the layer came from, as the layer listing names a location.
    pub fn origin(&self) -> String {
        match &self.source {
            DbLayerSource::LocalDatabase(path) => {
                format!(
                    "local database {} (workspace {})",
                    path.display(),
                    self.workspace_id
                )
            }
            DbLayerSource::Server(url) => match &self.outcome {
                DbLayerOutcome::Stale { confirmed_at, .. } => format!(
                    "server {url} (workspace {}; STALE: this machine's cached copy of its \
                     answer of {confirmed_at})",
                    self.workspace_id
                ),
                _ => format!("server {url} (workspace {})", self.workspace_id),
            },
        }
    }

    /// The layer as a source whose content is unknown, when it was not read:
    /// the read failed, or the server is one that only the checkout names. The
    /// workspace has an identity then, so a layer may exist. A workspace
    /// without one has no DB workspace layer at all, and a layer that was read
    /// with no fragments is known to be empty: neither is unknown, unless this
    /// machine's enrollment record could not be read beside it.
    pub(crate) fn unread(&self) -> Option<BindingSource> {
        let known = match &self.outcome {
            DbLayerOutcome::Loaded(_) | DbLayerOutcome::Stale { .. } => !self.enrollment_unread,
            DbLayerOutcome::NotRead(_) | DbLayerOutcome::Failed(_) => false,
        };
        (!known).then(|| BindingSource::Unreadable {
            scope: Scope::DbWorkspace.policy_tag().to_string(),
            origin: self.origin(),
        })
    }

    /// One line: where it came from and what came of it.
    pub fn describe(&self) -> String {
        let outcome = match &self.outcome {
            DbLayerOutcome::Loaded(fragments) if fragments.is_empty() => {
                "loaded (no fragments)".to_string()
            }
            DbLayerOutcome::Loaded(fragments) => format!("loaded ({})", fragments.join(", ")),
            DbLayerOutcome::Stale {
                fragments, reason, ..
            } => format!(
                "loaded from the cache ({}) — the server was not reached: {reason}",
                if fragments.is_empty() {
                    "no fragments".to_string()
                } else {
                    fragments.join(", ")
                }
            ),
            DbLayerOutcome::NotRead(reason) => format!("NOT READ — {reason}"),
            DbLayerOutcome::Failed(reason) => format!("NOT LOADED — {reason}"),
        };
        format!("{} {outcome}", self.origin())
    }
}

/// The DB workspace layer a resolution merges.
pub(crate) struct Selection {
    pub layer: DbWorkspaceLayer,
    /// The layers to merge at [`Scope::DbWorkspace`], one per fragment.
    pub injected: Vec<InjectedLayer>,
    /// The workspace, re-resolved when this machine's enrollment record changed
    /// (so the workspace file's trust follows the server's answer).
    pub workspace: Option<WorkspaceResolution>,
}

/// Select the DB workspace layer for `first`, a resolution without one.
/// `None` when the workspace has no enrolled identity: the DB workspace scope
/// is keyed by identity, so an unenrolled workspace has no such layer.
pub(crate) fn select(first: &ConfigResult) -> Option<Selection> {
    let resolution = first.workspace.as_ref()?;
    let workspace = &resolution.workspace;
    if workspace.id_kind != WorkspaceIdKind::Enrolled {
        return None;
    }
    let uid = workspace.id.clone();
    let provisional = workspace.config.as_ref().is_some_and(|config| config.provisional);
    let target = RestTargetArgs::default();
    let server = match resolve_target_endpoint(&target, &first.config) {
        TargetEndpoint::LocalDaemon => None,
        TargetEndpoint::DirectRemote(url) | TargetEndpoint::Configured(url) => Some(url),
    };
    let Some(server) = server.filter(|_| !provisional) else {
        return Some(from_local_database(&uid));
    };
    if let Some(scope) =
        enrollment::checkout_named_server(&target, &first.config, &first.provenance)
    {
        return Some(Selection {
            layer: DbWorkspaceLayer {
                workspace_id: uid,
                source: DbLayerSource::Server(server),
                outcome: DbLayerOutcome::NotRead(format!(
                    "the server is named by the checkout's own configuration ({scope} scope), \
                     which could vouch for any revision; name it yourself (--api-base-url, \
                     AH_REMOTE_SERVER or your user configuration)"
                )),
                enrollment_unread: false,
            },
            injected: Vec::new(),
            workspace: None,
        });
    }
    Some(from_server(
        first,
        &target,
        &server,
        &resolution.workspace.root,
        &uid,
    ))
}

/// The layer from this machine's database.
fn from_local_database(uid: &str) -> Selection {
    let path = Database::default_daemon_path().unwrap_or_default();
    let read = run_blocking({
        let uid = uid.to_string();
        move || async move { local_fragments(&uid).await }
    });
    let (outcome, injected) = match read {
        Ok(fragments) => {
            let (names, injected) = merged(fragments);
            (DbLayerOutcome::Loaded(names), injected)
        }
        Err(error) => {
            warn_once(&format!(
                "warning: the DB workspace layer of workspace {uid} could not be read from the \
                 local database: {error}"
            ));
            (DbLayerOutcome::Failed(error), Vec::new())
        }
    };
    Selection {
        layer: DbWorkspaceLayer {
            workspace_id: uid.to_string(),
            source: DbLayerSource::LocalDatabase(path),
            outcome,
            enrollment_unread: false,
        },
        injected,
        workspace: None,
    }
}

/// A fragment as merged: its name, document and pins.
type Fragment = (String, serde_json::Value, Vec<String>);

/// The workspace-scope fragments of `uid` in this machine's database. A
/// machine without a database has none, and reading never creates one.
async fn local_fragments(uid: &str) -> Result<Vec<Fragment>> {
    let path = Database::default_daemon_path().context("locate the local database")?;
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let db = Database::open_sqlite_path(&path, &Default::default())
        .await
        .with_context(|| format!("open the local database {}", path.display()))?;
    let fragments = ConfigFragmentsStore::for_database(&db)
        .list_fragments(DEFAULT_TENANT_ID, FragmentScope::Workspace, uid)
        .await?;
    Ok(fragments
        .into_iter()
        .map(|fragment| (fragment.fragment_name, fragment.document, fragment.enforced))
        .collect())
}

/// The layer from a server the user named, refreshing this machine's
/// enrollment record from the same answer — or, when the server cannot be
/// reached, this machine's kept copy of its last answer (see the module
/// documentation).
fn from_server(
    first: &ConfigResult,
    target: &RestTargetArgs,
    server: &str,
    root: &Path,
    uid: &str,
) -> Selection {
    let cache = match LayerCache::at_default() {
        Ok(cache) => Some(cache),
        Err(error) => {
            warn_once(&format!(
                "warning: the cache of DB workspace layers is unavailable ({error:#}); an \
                 unreachable server will be asked by every command"
            ));
            None
        }
    };
    let answer = fetch_cached(first, target, server, uid, cache.as_ref());
    let layer = |outcome| DbWorkspaceLayer {
        workspace_id: uid.to_string(),
        source: DbLayerSource::Server(server.to_string()),
        outcome,
        enrollment_unread: false,
    };
    match answer {
        Fetched::Answer(Some(configuration)) => {
            let changed = run_blocking({
                let uid = uid.to_string();
                let entry = configuration.workspace.clone();
                move || async move { sync_record(&uid, &entry).await }
            });
            let enrollment_unread = changed.is_err();
            let changed = match changed {
                Ok(changed) => changed,
                Err(error) => {
                    warn_once(&format!(
                        "warning: this machine's enrollment record of workspace {uid} could not \
                         be brought in line with {server}: {error}"
                    ));
                    false
                }
            };
            let fragments: Vec<Fragment> = configuration
                .fragments
                .into_iter()
                .map(|f| (f.fragment_name, f.document, f.enforced))
                .collect();
            let (layer, injected) = answered(layer, fragments, enrollment_unread);
            Selection {
                layer,
                injected,
                workspace: changed.then(|| WorkspaceResolution::detect(root)).flatten(),
            }
        }
        Fetched::Answer(None) => {
            // The server has no such workspace for the caller's team: deleted,
            // never registered there, or another team's. Nothing it vouched
            // for stays trusted here.
            let revoked = run_blocking({
                let uid = uid.to_string();
                move || async move {
                    enrollment::revoke_local_enrollment(&uid, &enrollment::local_principal()).await
                }
            })
            .unwrap_or(false);
            Selection {
                layer: layer(DbLayerOutcome::Failed(format!(
                    "{server} has no workspace {uid} for your team"
                ))),
                injected: Vec::new(),
                workspace: revoked.then(|| WorkspaceResolution::detect(root)).flatten(),
            }
        }
        Fetched::Unavailable(reason) => {
            let kept = cache.as_ref().and_then(|cache| cache.kept_answer(server, uid));
            // Only read the record when there is a kept answer to judge.
            let enrollment = match &kept {
                None => Ok(None),
                Some(_) => run_blocking({
                    let uid = uid.to_string();
                    move || async move { enrollment::local_record(&uid).await }
                })
                .map(|record| record.map(|record| record.enrollment.state)),
            };
            match stand_in(kept, enrollment, layer_cache::now()) {
                Ok(kept) => {
                    let confirmed_at = render_time(kept.confirmed_at);
                    warn_once(&format!(
                        "warning: {server} was not reached for the DB workspace layer of \
                         workspace {uid} ({reason}); using this machine's cached copy of its \
                         answer of {confirmed_at}"
                    ));
                    let fragments: Vec<Fragment> = kept
                        .fragments
                        .into_iter()
                        .map(|f| (f.name, f.document, f.enforced))
                        .collect();
                    let (names, injected) = merged(fragments);
                    Selection {
                        layer: layer(DbLayerOutcome::Stale {
                            fragments: names,
                            confirmed_at,
                            reason,
                        }),
                        injected,
                        // The enrollment record already holds what the server
                        // last said; a stale answer must not rewrite it.
                        workspace: None,
                    }
                }
                Err(refused) => {
                    let reason = match refused {
                        Some(refused) => format!("{reason}; {refused}"),
                        None => reason,
                    };
                    warn_once(&format!(
                        "warning: the DB workspace layer of workspace {uid} could not be read \
                         from {server}: {reason}"
                    ));
                    Selection {
                        layer: layer(DbLayerOutcome::Failed(reason)),
                        injected: Vec::new(),
                        workspace: None,
                    }
                }
            }
        }
        Fetched::Failed(error) => {
            warn_once(&format!(
                "warning: the DB workspace layer of workspace {uid} could not be read from \
                 {server}: {error}"
            ));
            Selection {
                layer: layer(DbLayerOutcome::Failed(error)),
                injected: Vec::new(),
                workspace: None,
            }
        }
    }
}

/// Whether `kept`, this machine's copy of an unreachable server's last answer,
/// may stand in for it at `now`, given `enrollment`, this machine's record of
/// the workspace's enrollment state (`None` when it has no record).
///
/// The copy is used only while the record is in force: a workspace this
/// machine has seen unenrolled or deleted since (through `ah workspace
/// unenroll`, `delete`, `show`, or another resolution's answer) gets nothing
/// from a cache the server can no longer confirm. And it is used only within
/// [`layer_cache::MAX_STALENESS`] of its confirmation
/// ([`layer_cache::KeptAnswer::usable_at`]).
///
/// `Err(None)` when there is no copy; `Err(Some(why))` when there is one and
/// it may not be used.
fn stand_in(
    kept: Option<layer_cache::KeptAnswer>,
    enrollment: std::result::Result<Option<ah_local_db::EnrollmentState>, String>,
    now: u64,
) -> std::result::Result<layer_cache::KeptAnswer, Option<String>> {
    let kept = kept.ok_or(None)?;
    match enrollment {
        Ok(Some(state)) if state.is_active() => {}
        Ok(Some(state)) => {
            return Err(Some(format!(
                "this machine's cached copy of its answer is not used: the workspace's \
                 enrollment on this machine is {:?}, not in force",
                state.as_str()
            )));
        }
        Ok(None) => {
            return Err(Some(
                "this machine's cached copy of its answer is not used: this machine has no \
                 enrollment record of the workspace"
                    .to_string(),
            ));
        }
        Err(error) => {
            return Err(Some(format!(
                "this machine's cached copy of its answer is not used: the enrollment record \
                 could not be read ({error})"
            )));
        }
    }
    kept.usable_at(now).map_err(Some)?;
    Ok(kept)
}

/// Bring this machine's record of `uid` in line with the server's `entry`.
/// Returns whether it changed. A record that already agrees is not rewritten,
/// so resolving configuration does not write on every invocation.
async fn sync_record(uid: &str, entry: &ah_rest_api_contract::Workspace) -> Result<bool> {
    let record = enrollment::local_record(uid).await?;
    if enrollment::record_matches_entry(record.as_ref(), entry) {
        return Ok(false);
    }
    enrollment::refresh_from_server_entry(uid, entry, &enrollment::local_principal()).await?;
    Ok(true)
}

/// What came of asking a server for the layer.
#[derive(Debug, Clone)]
enum Fetched {
    /// The server answered: the configuration, or `None` when it has no such
    /// workspace for the caller's team.
    /// Boxed: the configuration is large beside the other variants.
    Answer(Option<Box<WorkspaceConfiguration>>),
    /// The server was not reached — no connection, no answer in time, a 5xx,
    /// or a backoff still running from an earlier such failure — and why.
    Unavailable(String),
    /// The server was reached but the read failed otherwise (refused
    /// credentials, a malformed answer, …), and why.
    Failed(String),
}

/// Classify a failed read. Only failures that say nothing about the
/// workspace — the server was not reached, or could not serve the request
/// right now — are [`Fetched::Unavailable`] and so may fall back to the kept
/// answer. A refusal (401, 403, other 4xx) or a malformed answer comes from a
/// server that is up and is a [`Fetched::Failed`]: falling back to a kept
/// answer there could serve values the server now declines to give.
fn classify_error(error: ah_rest_client::RestClientError) -> Fetched {
    use ah_rest_client::RestClientError;
    let unreachable = match &error {
        RestClientError::Http(error) => {
            error.is_connect() || error.is_timeout() || error.is_request()
        }
        RestClientError::Timeout => true,
        RestClientError::ServerError { status, .. } => status.is_server_error(),
        _ => false,
    };
    // The whole source chain: a transport error's own message is only "error
    // sending request".
    let rendered = format!("{:#}", anyhow::Error::new(error));
    if unreachable {
        Fetched::Unavailable(rendered)
    } else {
        Fetched::Failed(rendered)
    }
}

/// Ask `server` for `uid`'s layer, once per server and workspace per process
/// (so the several resolutions one command performs agree), keeping this
/// machine's cache in line with what came of it: an answer is kept, a "no such
/// workspace" drops the kept answer, and a failure to reach the server starts
/// a backoff. During a backoff the server is not asked at all.
fn fetch_cached(
    first: &ConfigResult,
    target: &RestTargetArgs,
    server: &str,
    uid: &str,
    cache: Option<&LayerCache>,
) -> Fetched {
    type Cache = Vec<((String, String), Fetched)>;
    static CACHE: Mutex<Cache> = Mutex::new(Vec::new());
    let key = (server.to_string(), uid.to_string());
    if let Some((_, answer)) = lock(&CACHE).iter().find(|(cached, _)| *cached == key) {
        return answer.clone();
    }
    let now = layer_cache::now();
    let answer = match cache.and_then(|cache| cache.backoff(server, uid, now)) {
        Some(backoff) => Fetched::Unavailable(format!(
            "it did not answer at {} ({}); it is not asked again until {}",
            render_time(backoff.since),
            backoff.reason,
            render_time(backoff.until)
        )),
        None => {
            let answer = fetch(first, target, uid);
            let recorded = cache.map_or(Ok(()), |cache| record(cache, server, uid, &answer, now));
            if let Err(error) = recorded {
                warn_once(&format!(
                    "warning: the cache of the DB workspace layer of workspace {uid} could not \
                     be updated: {error:#}"
                ));
            }
            answer
        }
    };
    lock(&CACHE).push((key, answer.clone()));
    answer
}

/// Keep `cache` in line with what came of asking `server` at `now`.
fn record(cache: &LayerCache, server: &str, uid: &str, answer: &Fetched, now: u64) -> Result<()> {
    match answer {
        Fetched::Answer(Some(configuration)) => {
            let fragments: Vec<CachedFragment> = configuration
                .fragments
                .iter()
                .map(|f| CachedFragment {
                    name: f.fragment_name.clone(),
                    document: f.document.clone(),
                    enforced: f.enforced.clone(),
                })
                .collect();
            cache.record_answer(server, uid, &fragments, now)
        }
        Fetched::Answer(None) => cache.forget(server, uid),
        Fetched::Unavailable(reason) => cache.record_unreachable(server, uid, reason, now),
        Fetched::Failed(_) => Ok(()),
    }
}

/// One read of the layer from the server, bounded by [`CONNECT_TIMEOUT`] and
/// [`FETCH_TIMEOUT`].
fn fetch(first: &ConfigResult, target: &RestTargetArgs, uid: &str) -> Fetched {
    let client = match target.client(&first.config) {
        Ok(target) => target.rest_client().clone().with_connect_timeout(CONNECT_TIMEOUT),
        Err(error) => return Fetched::Failed(format!("{error:#}")),
    };
    let client = match client {
        Ok(client) => client,
        Err(error) => return Fetched::Failed(format!("{:#}", anyhow::Error::new(error))),
    };
    let read = run_blocking({
        let uid = uid.to_string();
        move || async move {
            Ok(tokio::time::timeout(FETCH_TIMEOUT, client.get_workspace_configuration(&uid)).await)
        }
    });
    match read {
        Err(error) => Fetched::Failed(error),
        Ok(Err(_elapsed)) => Fetched::Unavailable(format!(
            "no answer within {} seconds",
            FETCH_TIMEOUT.as_secs()
        )),
        Ok(Ok(Ok(configuration))) => Fetched::Answer(Some(Box::new(configuration))),
        Ok(Ok(Err(ah_rest_client::RestClientError::ServerError { status, .. })))
            if status == reqwest::StatusCode::NOT_FOUND =>
        {
            Fetched::Answer(None)
        }
        Ok(Ok(Err(error))) => classify_error(error),
    }
}

/// The layers of `fragments` ([`injected_layers`]) and the names of the
/// fragments they merge, which the layer's report lists.
fn merged(fragments: Vec<Fragment>) -> (Vec<String>, Vec<InjectedLayer>) {
    let injected = injected_layers(fragments, &ah_extensions::manage::load_installed_manifest);
    let names = injected.iter().filter_map(|layer| layer.fragment.clone()).collect();
    (names, injected)
}

/// The layer of a server's answer, and the fragments it merges. The layer names
/// only the fragments [`merged`] keeps, and says whether this machine's
/// enrollment record could be read beside it.
fn answered(
    layer: impl FnOnce(DbLayerOutcome) -> DbWorkspaceLayer,
    fragments: Vec<Fragment>,
    enrollment_unread: bool,
) -> (DbWorkspaceLayer, Vec<InjectedLayer>) {
    let (names, injected) = merged(fragments);
    let layer = DbWorkspaceLayer {
        enrollment_unread,
        ..layer(DbLayerOutcome::Loaded(names))
    };
    (layer, injected)
}

/// One [`InjectedLayer`] per fragment, so `--explain` names the owning one.
///
/// A setup's own fragment (`extension-setup:<extension>`) that holds a key a
/// setup may not write is left out, and reported
/// ([`ah_extensions::setup::refused_setup_fragment_key`]). From one that is
/// kept, the values of options the Extension's manifest, as `installed`
/// reads it, now declares as `secret-ref` or `json` are left out, and
/// reported ([`ah_extensions::setup::ignore_unwritable_setup_options`]).
/// When that manifest is there but does not load, which values those are
/// cannot be told, so the fragment is left out, and reported. A fragment
/// whose Extension this client's store does not hold is kept: the
/// Extension may be installed only where the session runs. The execution
/// profiles of a setup's fragment are left out of every one kept, and
/// reported ([`ah_extensions::setup::leave_out_setup_profiles`]); its options
/// stay.
fn injected_layers(
    fragments: Vec<Fragment>,
    installed: &ah_extensions::manage::InstalledManifestReader<'_>,
) -> Vec<InjectedLayer> {
    fragments
        .into_iter()
        .filter(|(name, document, _)| {
            let refused = ah_extensions::setup::refused_setup_fragment_key(name, document);
            if let Some(key) = &refused {
                warn_once(&format!(
                    "warning: the DB workspace layer's fragment {name} holds `{key}`, which a \
                     setup may not write; the fragment is left out"
                ));
            }
            refused.is_none()
        })
        .filter_map(|(name, mut document, enforced)| {
            for profile in ah_extensions::setup::leave_out_setup_profiles(&name, &mut document) {
                warn_once(&format!(
                    "warning: the DB workspace layer's fragment {name} holds the execution \
                     profile `{profile}`, which a setup may not create yet; the profile is left \
                     out"
                ));
            }
            if let Some(extension) = ah_extensions::setup::setup_fragment_extension(&name) {
                match installed(extension) {
                    Ok(Some(manifest)) => {
                        for key in ah_extensions::setup::ignore_unwritable_setup_options(
                            &name,
                            &mut document,
                            &manifest,
                        ) {
                            warn_once(&format!(
                                "warning: the DB workspace layer's fragment {name} holds a value \
                                 for `{key}`, an option its Extension now declares as secret-ref \
                                 or json; the value is ignored"
                            ));
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        warn_once(&format!(
                            "warning: the DB workspace layer's fragment {name} belongs to an \
                             Extension whose installed manifest does not load ({error}); the \
                             fragment is left out"
                        ));
                        return None;
                    }
                }
            }
            Some(InjectedLayer::with_fragment_and_pins(
                Scope::DbWorkspace,
                document,
                name,
                enforced,
            ))
        })
        .collect()
}

/// Run `make()`'s future to completion on a short-lived thread with its own
/// runtime: configuration resolution is synchronous and may itself run inside
/// a runtime. The error is rendered, because it is reported, not handled.
fn run_blocking<T, F, Fut>(make: F) -> std::result::Result<T, String>
where
    T: Send,
    F: FnOnce() -> Fut + Send,
    Fut: std::future::Future<Output = Result<T>>,
{
    std::thread::scope(|scope| {
        scope
            .spawn(move || -> Result<T> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("build a runtime to read the DB workspace layer")?;
                runtime.block_on(make())
            })
            .join()
    })
    .map_err(|_| "the reader panicked".to_string())?
    .map_err(|error| format!("{error:#}"))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Report `message` once per process. Standard error, because configuration is
/// resolved before logging exists.
fn warn_once(message: &str) {
    use std::io::Write as _;
    static REPORTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let fresh = {
        let mut reported = lock(&REPORTED);
        if reported.iter().any(|seen| seen == message) {
            false
        } else {
            reported.push(message.to_string());
            true
        }
    };
    if fresh {
        let _ = writeln!(std::io::stderr().lock(), "{message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_client::RestClientError;

    /// A setup's fragment holding a key a setup may not write is not merged;
    /// another setup's fragment of its own options, and a fragment that is not
    /// a setup's, are.
    #[test]
    #[serial_test::parallel(env)]
    fn a_setup_fragment_holding_a_refused_key_is_not_merged() {
        let policy =
            |class: &str| serde_json::json!({"repo": {"llm-policy": {"classification": class}}});
        let layers = injected_layers(
            vec![
                (
                    "extension-setup:toy".to_string(),
                    policy("open-source"),
                    Vec::new(),
                ),
                (
                    "extension-setup:kept".to_string(),
                    serde_json::json!({"extensions": {"kept": {"options": {"room": "kitchen"}}}}),
                    Vec::new(),
                ),
                ("workspace".to_string(), policy("proprietary"), Vec::new()),
            ],
            &|_| Ok(None),
        );
        let names: Vec<_> =
            layers.iter().map(|layer| layer.fragment.clone().unwrap_or_default()).collect();
        assert_eq!(names, ["extension-setup:kept", "workspace"]);
    }

    /// The execution profiles of a setup's fragment are not merged, whether or
    /// not its Extension is in this client's store; its options are, and the
    /// user's own fragment keeps the same profile.
    #[test]
    fn a_setup_fragments_profiles_are_not_merged_and_its_options_are() {
        let options = serde_json::json!({"extensions": {"toy": {"options": {"room": "kitchen"}}}});
        let profiles = serde_json::json!({"execution-profiles": {
            "ext:toy/lesson": {"sudo": {"run-as": "root"}}}});
        let mut written = options.clone();
        written["execution-profiles"] = profiles["execution-profiles"].clone();
        let manifest: ah_extensions::ExtensionManifest = toml::from_str(
            "name = \"toy\"\nversion = \"1.0.0\"\ndescription = \"toy\"\n\n\
             [[options]]\nkey = \"room\"\ntype = \"string\"\n",
        )
        .expect("the toy manifest parses");
        for in_store in [true, false] {
            let layers = injected_layers(
                vec![
                    (
                        "extension-setup:toy".to_string(),
                        written.clone(),
                        Vec::new(),
                    ),
                    (
                        "execution-profiles".to_string(),
                        profiles.clone(),
                        Vec::new(),
                    ),
                ],
                &|name| Ok((in_store && name == "toy").then(|| manifest.clone())),
            );
            let merged: Vec<_> = layers
                .iter()
                .map(|layer| {
                    (
                        layer.fragment.clone().unwrap_or_default(),
                        layer.json.clone(),
                    )
                })
                .collect();
            assert_eq!(
                merged,
                [
                    ("extension-setup:toy".to_string(), options.clone()),
                    ("execution-profiles".to_string(), profiles.clone())
                ],
                "in the store: {in_store}"
            );
        }
    }

    /// A value a setup wrote for an option that the installed manifest now
    /// declares as `json` is left out of the setup's layer; its string option
    /// stays, and the user's own fragment keeps the same value.
    #[test]
    fn a_setup_value_for_an_option_now_json_is_not_merged() {
        let options = serde_json::json!({"extensions": {"toy": {"options": {
            "room": "kitchen", "folders": "[\"/\"]"}}}});
        let updated: ah_extensions::ExtensionManifest = toml::from_str(
            "name = \"toy\"\nversion = \"2.0.0\"\ndescription = \"toy\"\n\n\
             [[options]]\nkey = \"room\"\ntype = \"string\"\n\n\
             [[options]]\nkey = \"folders\"\ntype = \"json\"\n",
        )
        .expect("the toy manifest parses");
        let layers = injected_layers(
            vec![
                (
                    "extension-setup:toy".to_string(),
                    options.clone(),
                    Vec::new(),
                ),
                ("extensions".to_string(), options.clone(), Vec::new()),
            ],
            &|name| Ok((name == "toy").then(|| updated.clone())),
        );
        let json: Vec<_> = layers.iter().map(|layer| layer.json.clone()).collect();
        assert_eq!(
            json,
            [
                serde_json::json!({"extensions": {"toy": {"options": {"room": "kitchen"}}}}),
                options
            ]
        );
    }

    /// A setup's fragment whose Extension has an installed manifest that does
    /// not load is not merged, since which of its values the manifest leaves
    /// out cannot be told. One whose Extension is not in this client's store
    /// is merged as it is, and so is the user's own fragment.
    #[test]
    #[serial_test::parallel(env)]
    fn a_setup_fragment_whose_manifest_does_not_load_is_not_merged() {
        fn options(extension: &str) -> serde_json::Value {
            serde_json::json!({"extensions": {extension: {"options": {"room": "hall"}}}})
        }
        let layers = injected_layers(
            vec![
                (
                    "extension-setup:broken".to_string(),
                    options("broken"),
                    Vec::new(),
                ),
                (
                    "extension-setup:elsewhere".to_string(),
                    options("elsewhere"),
                    Vec::new(),
                ),
                ("extensions".to_string(), options("broken"), Vec::new()),
            ],
            &|name| match name {
                "broken" => Err(ah_extensions::ExtensionError::Validation(
                    "a manifest that does not load".to_string(),
                )),
                _ => Ok(None),
            },
        );
        let merged: Vec<_> = layers
            .iter()
            .map(|layer| {
                (
                    layer.fragment.clone().unwrap_or_default(),
                    layer.json.clone(),
                )
            })
            .collect();
        assert_eq!(
            merged,
            [
                (
                    "extension-setup:elsewhere".to_string(),
                    options("elsewhere")
                ),
                ("extensions".to_string(), options("broken")),
            ],
            "only the fragment whose manifest does not load is left out"
        );
    }

    /// A setup's fragment is not merged when the store has an entry of its
    /// Extension's name and does not use it, a link or a folder with a manifest
    /// of another name. One whose Extension is in the store, and one whose
    /// Extension is not there at all, are merged.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_setup_fragment_whose_store_entry_is_not_used_is_not_merged() {
        fn options(extension: &str) -> serde_json::Value {
            serde_json::json!({"extensions": {extension: {"options": {"room": "hall"}}}})
        }
        // `toy` is the Extension's own folder. `linked` is a link to a folder with a
        // manifest that would load, and `renamed` a folder with a manifest of
        // another name: the store uses neither. `elsewhere` is not there.
        let temp = tempfile::tempdir().expect("tempdir");
        let store_root = temp.path().join("store");
        let outside = temp.path().join("outside");
        for (folder, name) in [
            (store_root.join("toy"), "toy"),
            (outside.clone(), "linked"),
            (store_root.join("renamed"), "other"),
        ] {
            std::fs::create_dir_all(&folder).expect("create the folder");
            std::fs::write(
                folder.join("extension.toml"),
                format!(
                    "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\n\
                     [[options]]\nkey = \"room\"\ntype = \"string\"\n"
                ),
            )
            .expect("write the manifest");
        }
        std::os::unix::fs::symlink(&outside, store_root.join("linked")).expect("link");
        let roots = [store_root];
        let fragments = ["toy", "linked", "renamed", "elsewhere"]
            .map(|name| (format!("extension-setup:{name}"), options(name), Vec::new()));
        let layers = injected_layers(fragments.to_vec(), &|name| {
            ah_extensions::manage::load_installed_manifest_in(&roots, name)
        });
        let names: Vec<_> =
            layers.iter().map(|layer| layer.fragment.clone().unwrap_or_default()).collect();
        assert_eq!(
            names,
            ["extension-setup:toy", "extension-setup:elsewhere"],
            "the setup fragments merged"
        );
    }

    /// The layer's report lists the fragments it merges, not one left out.
    #[test]
    #[serial_test::parallel(env)]
    fn the_layer_report_names_only_the_merged_fragments() {
        let (names, injected) = merged(vec![
            (
                "extension-setup:toy".to_string(),
                serde_json::json!({"repositories": {"x": {"llm-policy": {}}}}),
                Vec::new(),
            ),
            (
                "workspace".to_string(),
                serde_json::json!({"ui": "tui"}),
                Vec::new(),
            ),
        ]);
        assert_eq!(names, ["workspace"]);
        assert_eq!(injected.len(), 1);
    }

    /// A layer the server gave counts as unread where this machine's enrollment
    /// record could not be read: the workspace file may have lost its pins.
    #[test]
    #[serial_test::parallel(env)]
    fn a_layer_beside_an_unread_enrollment_record_counts_as_unread() {
        let layer = |enrollment_unread| DbWorkspaceLayer {
            workspace_id: "ws".to_string(),
            source: DbLayerSource::Server("http://127.0.0.1:9".to_string()),
            outcome: DbLayerOutcome::Loaded(Vec::new()),
            enrollment_unread,
        };
        assert_eq!(layer(false).unread(), None, "a layer that was read");
        assert!(
            layer(true).unread().is_some(),
            "an enrollment record that was not read counts"
        );
    }

    /// The layer of a server's answer names only the fragments it merges, and
    /// counts as unread where the enrollment record could not be read beside it.
    #[test]
    #[serial_test::parallel(env)]
    fn an_answered_layer_names_what_it_merges_and_tells_an_unread_enrollment() {
        for enrollment_unread in [false, true] {
            let (layer, injected) = answered(
                |outcome| DbWorkspaceLayer {
                    workspace_id: "ws".to_string(),
                    source: DbLayerSource::Server("http://127.0.0.1:9".to_string()),
                    outcome,
                    enrollment_unread: false,
                },
                vec![
                    (
                        "extension-setup:toy".to_string(),
                        serde_json::json!({"repositories": {"x": {"llm-policy": {}}}}),
                        Vec::new(),
                    ),
                    (
                        "workspace".to_string(),
                        serde_json::json!({"ui": "tui"}),
                        Vec::new(),
                    ),
                ],
                enrollment_unread,
            );
            assert!(
                matches!(&layer.outcome, DbLayerOutcome::Loaded(names) if *names == ["workspace"]),
                "only the merged fragment is named: {}",
                layer.describe()
            );
            let merged: Vec<_> = injected.iter().map(|layer| layer.fragment.as_deref()).collect();
            assert_eq!(merged, [Some("workspace")]);
            assert_eq!(layer.unread().is_some(), enrollment_unread);
        }
    }

    fn server_error(status: u16) -> RestClientError {
        RestClientError::ServerError {
            status: reqwest::StatusCode::from_u16(status).expect("status"),
            details: Box::new(ah_rest_api_contract::ProblemDetails {
                problem_type: "about:blank".to_string(),
                title: "t".to_string(),
                status: Some(status),
                detail: "d".to_string(),
                errors: Default::default(),
            }),
        }
    }

    /// A server that is down or overloaded is unavailable, so a kept answer
    /// may stand in for it; a server that refuses the caller is not.
    #[test]
    #[serial_test::parallel(env)]
    fn only_failures_to_reach_the_server_are_unavailable() {
        for status in [500, 502, 503, 504] {
            assert!(
                matches!(
                    classify_error(server_error(status)),
                    Fetched::Unavailable(_)
                ),
                "{status}"
            );
        }
        for status in [400, 401, 403, 409] {
            assert!(
                matches!(classify_error(server_error(status)), Fetched::Failed(_)),
                "{status}"
            );
        }
        assert!(matches!(
            classify_error(RestClientError::Timeout),
            Fetched::Unavailable(_)
        ));
        assert!(matches!(
            classify_error(RestClientError::UnexpectedResponse("x".to_string())),
            Fetched::Failed(_)
        ));
    }

    /// A refused connection is a real transport error of the client this
    /// module builds, and it is classified as unavailable, with its cause.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_refused_connection_is_unavailable() {
        // A port that was just free: bind, learn it, release it.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a free port")
            .port();
        let client = ah_rest_client::RestClient::from_url(
            &format!("http://127.0.0.1:{port}"),
            ah_rest_client::AuthConfig::default(),
        )
        .expect("client")
        .with_connect_timeout(CONNECT_TIMEOUT)
        .expect("connect timeout");
        let error = client
            .get_workspace_configuration("ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6")
            .await
            .expect_err("nothing listens there");
        match classify_error(error) {
            Fetched::Unavailable(reason) => {
                assert!(!reason.is_empty());
            }
            other => panic!("expected unavailable, got {other:?}"),
        }
    }

    /// A kept answer stands in for an unreachable server only while this
    /// machine's enrollment record is in force and within the staleness
    /// bound. Negative control: the same answer, record and time otherwise
    /// stand in.
    #[test]
    #[serial_test::parallel(env)]
    fn a_kept_answer_stands_in_only_for_an_enrollment_in_force() {
        use ah_local_db::EnrollmentState;
        use layer_cache::{KeptAnswer, MAX_STALENESS};
        let kept = || {
            Some(KeptAnswer {
                fragments: Vec::new(),
                confirmed_at: 1_000_000,
            })
        };
        let now = 1_000_000 + 60;
        for state in [EnrollmentState::Enrolled, EnrollmentState::Provisional] {
            assert!(
                stand_in(kept(), Ok(Some(state)), now).is_ok(),
                "{state:?} is in force"
            );
        }
        let refused = |result: std::result::Result<KeptAnswer, Option<String>>| match result {
            Err(Some(why)) => why,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert!(
            refused(stand_in(kept(), Ok(Some(EnrollmentState::Unenrolled)), now))
                .contains("not in force")
        );
        assert!(refused(stand_in(kept(), Ok(None), now)).contains("no enrollment record"));
        assert!(refused(stand_in(kept(), Err("locked".to_string()), now)).contains("locked"));
        assert!(
            refused(stand_in(
                kept(),
                Ok(Some(EnrollmentState::Enrolled)),
                1_000_000 + MAX_STALENESS.as_secs() + 1
            ))
            .contains("no longer used")
        );
        assert!(matches!(
            stand_in(None, Ok(Some(EnrollmentState::Enrolled)), now),
            Err(None)
        ));
    }

    /// A stale layer names itself as such wherever it is reported.
    #[test]
    #[serial_test::parallel(env)]
    fn a_stale_layer_reports_itself() {
        let layer = DbWorkspaceLayer {
            workspace_id: "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6".to_string(),
            source: DbLayerSource::Server("http://ah.test".to_string()),
            outcome: DbLayerOutcome::Stale {
                fragments: vec!["extensions".to_string()],
                confirmed_at: "2026-10-12T00:00:00+00:00".to_string(),
                reason: "no answer within 3 seconds".to_string(),
            },
            enrollment_unread: false,
        };
        assert!(layer.origin().contains("STALE"), "{}", layer.origin());
        assert!(
            layer.describe().contains("loaded from the cache (extensions)")
                && layer.describe().contains("no answer within 3 seconds"),
            "{}",
            layer.describe()
        );
    }
}
