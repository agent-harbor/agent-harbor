// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The preparer: drives one materializer through describe, resolve, plan and
//! materialize, and applies the checks every adapter is held to.
//!
//! - `describe` and `plan` are pure: they run with no network and a read-only
//!   filesystem (see [`crate::client`]).
//! - `resolve` runs in the preparer-owned cache, the only place it may write,
//!   and its snapshot must be content-addressed.
//! - `resolve` and `materialize` are confined by default
//!   ([`PreparerOptions::fetch_isolation`]): in the session sandbox with only
//!   the cache, or only the staging directory, writable; a network only when
//!   `network.fetch` is granted, in a namespace of its own whose only way out
//!   is the egress guard ([`crate::egress`]); and credentials only from a
//!   [`crate::credentials`] broker, scoped to the repositories whose
//!   reference the caller releases ([`PreparerOptions::credentials`]): the
//!   authorized plan's for `materialize`, the caller's [`ResolveScope`] for
//!   `resolve`.
//! - A plan is judged by [`crate::validate::validate_plan`] before anything is
//!   written, and the destination must be absent or an empty directory before
//!   the materializer is invoked.
//! - `materialize` writes into a fresh staging directory beside the
//!   destination. Its result is compared with the authorized plan and the
//!   staging directory inspected ([`crate::verify`]); only then is it renamed
//!   onto the destination. A failed, refused, cancelled or killed attempt
//!   publishes nothing.
//! - Every materialization runs under a durable invocation key
//!   ([`crate::invocation`]); a retry is idempotent, also after a restart.

use crate::capability;
use crate::client::{
    CancelToken, Confinement, FetchSandbox, Invoked, Isolation, ProjectMaterializerClient,
};
use crate::credentials::{CredentialGrant, CredentialRelease, ResolveScope};
use crate::error::{ProjectMaterializerError as Error, Result};
use crate::invocation::{
    InvocationKey, InvocationRecord, InvocationState, InvocationStore, sync_dir,
};
use crate::protocol::{
    DescribeParams, DescribeResult, MaterializeParams, MaterializeResult, Operation,
    PATH_SELECTION_SCHEMA_VERSION, PROTOCOL_VERSION, PathIsolation, PathSelection, Plan,
    PlanParams, ResolutionSnapshot, ResolveParams, ResolveResult, SourceSpec, current_platform,
};
use crate::snapshots::SnapshotStore;
use crate::validate::{DestinationState, PlanAuthorization, check_destination, validate_plan};
use crate::verify::{compare_result, inspect_layout};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The directories a preparer owns.
#[derive(Clone, Debug)]
pub struct PreparerDirs {
    /// The resolve cache root; each materializer gets `<cache>/<id>`.
    pub cache_dir: PathBuf,
    /// Durable state: invocation records and scratch directories.
    pub state_dir: PathBuf,
}

/// A side effect the preparer performs, reported to an [`EffectObserver`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreparerEffect {
    /// `resolve` ran: it fetches from repository remotes into the cache.
    Resolve,
    /// `materialize` ran: it clones repositories into a staging directory.
    Materialize,
    /// The credential broker of a confined `resolve` or `materialize` refused
    /// this many credential requests: Git asked for a repository whose
    /// reference the contract does not release (WA3's server preparation
    /// reports it, so a refusal is observable rather than only a failed
    /// fetch).
    CredentialsRefused(usize),
}

/// Receives the preparer's side effects, so a server can count them
/// (`specs/Execution-Profiles.md` § "API and WebUI": a pure preview must
/// fetch and clone nothing). The pure operations, `describe` and `plan`, are
/// not reported.
#[derive(Clone)]
pub struct EffectObserver(std::sync::Arc<dyn Fn(PreparerEffect) + Send + Sync>);

impl EffectObserver {
    /// An observer calling `observe` for every effect.
    pub fn new(observe: impl Fn(PreparerEffect) + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(observe))
    }

    fn report(&self, effect: PreparerEffect) {
        (self.0)(effect);
    }
}

impl std::fmt::Debug for EffectObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EffectObserver")
    }
}

/// Preparer policy.
#[derive(Clone, Debug)]
pub struct PreparerOptions {
    /// How the pure operations are isolated.
    pub isolation: Isolation,
    /// When the sandbox cannot be set up, run pure operations unconfined
    /// (reported) instead of failing.
    pub fall_back_to_unconfined: bool,
    /// How `resolve` and `materialize` are isolated. [`Isolation::Sandbox`]
    /// (the default) confines them (see the module docs); there is no
    /// automatic fallback, so where no sandbox exists they fail.
    /// [`Isolation::Unconfined`] runs them with the invoking user's rights,
    /// as WA2 did; only an interactive caller acting for its own user (`ah
    /// workspace materialize`) may choose it, and reports it.
    pub fetch_isolation: Isolation,
    /// Host locations a confined fetch may read besides the system paths,
    /// the materializer's directory, the workspace source (when it is local)
    /// and, for `materialize`, the cache: the local remotes (`file://` or
    /// path URLs, their alternates) the caller trusts. None may lie below
    /// `/tmp` or `/dev/shm`, which the sandbox replaces.
    pub readable_paths: Vec<PathBuf>,
    /// The credential references the admitted contract releases, and their
    /// source. `None` releases nothing: a confined fetch has no credential.
    pub credentials: Option<CredentialRelease>,
    /// Capabilities this preparer grants.
    pub granted_capabilities: BTreeSet<String>,
    /// Receives every side effect (`resolve`, `materialize`).
    pub observer: Option<EffectObserver>,
}

impl Default for PreparerOptions {
    fn default() -> Self {
        Self {
            isolation: crate::client::default_isolation(),
            fall_back_to_unconfined: false,
            fetch_isolation: Isolation::Sandbox,
            readable_paths: Vec::new(),
            credentials: None,
            granted_capabilities: capability::default_granted(),
            observer: None,
        }
    }
}

/// `describe`'s result, checked.
#[derive(Clone, Debug)]
pub struct Described {
    /// The result.
    pub result: DescribeResult,
    /// How it was isolated.
    pub isolation: Isolation,
}

/// `plan`'s result, checked against its snapshot.
#[derive(Clone, Debug)]
pub struct Planned {
    /// The plan.
    pub plan: Plan,
    /// How it was isolated.
    pub isolation: Isolation,
}

/// A plan that passed every check for one destination. Only
/// [`ProjectMaterializerPreparer::authorize`] makes one, so `materialize`
/// cannot be handed an unchecked plan.
#[derive(Clone, Debug)]
pub struct AuthorizedPlan {
    plan: Plan,
    destination: PathBuf,
    digest: String,
}

impl AuthorizedPlan {
    /// The plan.
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// The absolute destination.
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// The plan's content address.
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// The outcome of `materialize`.
#[derive(Clone, Debug)]
pub struct Materialized {
    /// The verified result.
    pub result: MaterializeResult,
    /// The published destination.
    pub destination: PathBuf,
    /// The invocation key.
    pub key: InvocationKey,
    /// Whether the materializer ran (`false` when a retry found the key's
    /// published result).
    pub invoked: bool,
}

/// A preparer for one materializer.
#[derive(Clone, Debug)]
pub struct ProjectMaterializerPreparer {
    client: ProjectMaterializerClient,
    dirs: PreparerDirs,
    options: PreparerOptions,
}

impl ProjectMaterializerPreparer {
    /// A preparer driving `client`.
    pub fn new(
        client: ProjectMaterializerClient,
        dirs: PreparerDirs,
        options: PreparerOptions,
    ) -> Self {
        Self {
            client,
            dirs,
            options,
        }
    }

    /// The client.
    pub fn client(&self) -> &ProjectMaterializerClient {
        &self.client
    }

    fn report(&self, effect: PreparerEffect) {
        if let Some(observer) = &self.options.observer {
            observer.report(effect);
        }
    }

    /// The directories this preparer owns.
    pub fn dirs(&self) -> &PreparerDirs {
        &self.dirs
    }

    /// The materializer's cache directory.
    pub fn cache_dir(&self) -> PathBuf {
        self.dirs.cache_dir.join(&self.client.descriptor().id)
    }

    /// The capabilities a plan of this materializer may need: what the
    /// preparer grants, narrowed to what the descriptor declares.
    pub fn granted_capabilities(&self) -> BTreeSet<String> {
        self.client
            .descriptor()
            .required_capabilities
            .iter()
            .filter(|name| self.options.granted_capabilities.contains(*name))
            .cloned()
            .collect()
    }

    /// Run a pure operation in a fresh scratch directory.
    async fn pure<P: serde::Serialize, R: serde::de::DeserializeOwned>(
        &self,
        operation: Operation,
        params: &P,
    ) -> Result<Invoked<R>> {
        let scratch_root = self.dirs.state_dir.join("scratch");
        std::fs::create_dir_all(&scratch_root)
            .map_err(|e| Error::io("cannot create", &scratch_root, e))?;
        let scratch = tempfile::TempDir::new_in(&scratch_root)
            .map_err(|e| Error::io("cannot create a scratch directory in", &scratch_root, e))?;
        let confinement = Confinement::Pure {
            scratch: scratch.path().to_path_buf(),
            isolation: self.options.isolation,
        };
        match self.client.invoke(operation, params, &confinement, None).await {
            Err(Error::Sandbox { .. }) if self.options.fall_back_to_unconfined => {
                tracing::warn!(%operation, "sandbox unavailable; running the pure operation unconfined");
                let confinement = Confinement::Pure {
                    scratch: scratch.path().to_path_buf(),
                    isolation: Isolation::Unconfined,
                };
                self.client.invoke(operation, params, &confinement, None).await
            }
            other => other,
        }
    }

    /// `describe`, checked: the materializer speaks our protocol version, runs
    /// on this platform, the descriptor's capabilities are granted, and the
    /// descriptor's configuration matches its published schema.
    pub async fn describe(&self) -> Result<Described> {
        let invoked: Invoked<DescribeResult> =
            self.pure(Operation::Describe, &DescribeParams {}).await?;
        let result = invoked.result;
        if !result.protocol_versions.contains(&PROTOCOL_VERSION) {
            return Err(Error::UnsupportedProtocolVersion {
                context: format!("materializer {} does not list it", result.name),
                found: PROTOCOL_VERSION.to_string(),
                supported: result.protocol_versions.clone(),
            });
        }
        if !result.platforms.iter().any(|platform| platform == current_platform()) {
            return Err(Error::Unsupported(format!(
                "materializer {} does not run on {} (it supports {})",
                result.name,
                current_platform(),
                result.platforms.join(", ")
            )));
        }
        let descriptor = self.client.descriptor();
        let refused: Vec<&String> = descriptor
            .required_capabilities
            .iter()
            .filter(|name| !self.options.granted_capabilities.contains(*name))
            .collect();
        if !refused.is_empty() {
            return Err(Error::Unsupported(format!(
                "materializer {} requires {:?}, which this preparer does not grant",
                descriptor.id, refused
            )));
        }
        let config = descriptor.config.clone().unwrap_or_else(|| serde_json::json!({}));
        crate::schema::validate_config(&result.config_schema, &config)
            .map_err(|errors| Error::InvalidConfiguration { errors })?;
        Ok(Described {
            result,
            isolation: invoked.isolation.unwrap_or(Isolation::Unconfined),
        })
    }

    /// How `resolve` and `materialize` run under this preparer.
    pub fn fetch_isolation(&self) -> Isolation {
        self.options.fetch_isolation
    }

    /// Where a fetching operation runs: unconfined in `writable`, or in the
    /// session sandbox with `writable` its only writable path, `readable`
    /// (and the caller's [`PreparerOptions::readable_paths`]) readable, a
    /// network only when `network.fetch` is granted (its own namespace, whose
    /// only way out is the egress guard), and a credential
    /// broker for `grants` when `credentials.repository` is granted. The
    /// broker lives as long as the returned value.
    fn fetch_confinement(
        &self,
        writable: PathBuf,
        readable: Vec<PathBuf>,
        grants: Vec<CredentialGrant>,
    ) -> Result<(Confinement, Option<Broker>)> {
        if self.options.fetch_isolation == Isolation::Unconfined {
            return Ok((Confinement::Direct { cwd: writable }, None));
        }
        let granted = self.granted_capabilities();
        let broker: Option<Broker> = match &self.options.credentials {
            Some(release)
                if granted.contains(capability::CREDENTIALS_REPOSITORY) && !grants.is_empty() =>
            {
                Some(start_broker(release, &grants)?)
            }
            _ => None,
        };
        // Only the Unix broker below fills in `env`/`endpoint_dirs`.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut sandbox = FetchSandbox {
            writable,
            readable: self.options.readable_paths.iter().cloned().chain(readable).collect(),
            network: granted.contains(capability::NETWORK_FETCH),
            env: Vec::new(),
            endpoint_dirs: Vec::new(),
        };
        #[cfg(unix)]
        if let Some(broker) = &broker {
            sandbox.env = broker.git_environment();
            sandbox.endpoint_dirs = vec![broker.dir().to_path_buf()];
        }
        Ok((Confinement::Fetch(sandbox), broker))
    }

    /// `resolve` in the materializer's cache directory; the snapshot must be
    /// content-addressed. No credential is released (see
    /// [`resolve_scoped`](Self::resolve_scoped)).
    pub async fn resolve(&self, source: &SourceSpec) -> Result<ResolutionSnapshot> {
        self.resolve_scoped(source, &ResolveScope::default()).await
    }

    /// `resolve`, with the released credentials scoped to `scope`'s
    /// repositories. Confined, the cache is its only writable path and the
    /// workspace source (when it is a local path or `file://` URL) is
    /// readable.
    pub async fn resolve_scoped(
        &self,
        source: &SourceSpec,
        scope: &ResolveScope,
    ) -> Result<ResolutionSnapshot> {
        let cache = self.cache_dir();
        std::fs::create_dir_all(&cache).map_err(|e| Error::io("cannot create", &cache, e))?;
        let params = ResolveParams {
            source: source.clone(),
            cache_dir: cache.display().to_string(),
        };
        let grants = self
            .options
            .credentials
            .as_ref()
            .map(|release| release.grants_for_scope(scope))
            .unwrap_or_default();
        let (confinement, broker) =
            self.fetch_confinement(cache, local_location(&source.repository), grants)?;
        self.report(PreparerEffect::Resolve);
        let outcome = self.client.invoke(Operation::Resolve, &params, &confinement, None).await;
        self.report_refusals(broker.as_ref());
        let invoked: Invoked<ResolveResult> = outcome?;
        let snapshot = invoked.result.snapshot;
        check_snapshot(&snapshot)?;
        // Recorded for pure previews, which plan from the latest resolved
        // snapshot instead of fetching. Recording is a cache of a result that
        // already succeeded, so a failure to record is reported, not fatal.
        if let Err(error) =
            SnapshotStore::new(&self.dirs.state_dir).record(&self.client.descriptor().id, &snapshot)
        {
            tracing::warn!(%error, "cannot record the resolution snapshot for previews");
        }
        Ok(snapshot)
    }

    /// `plan` from a content-addressed snapshot, with no network and a
    /// read-only filesystem.
    pub async fn plan(
        &self,
        snapshot: &ResolutionSnapshot,
        projects: &[String],
        repositories: Option<&[String]>,
    ) -> Result<Planned> {
        self.plan_with_paths(snapshot, projects, repositories, None).await
    }

    /// [`plan`](Self::plan) with an optional path-prefix selection of one
    /// repository (`specs/Workspace-Repositories.md` § "Path-prefix
    /// selections").
    ///
    /// A path selection is sent only to a materializer whose `describe`
    /// reports [`PATH_SELECTION_SCHEMA_VERSION`] or later; an older one is
    /// refused with [`Error::UnsupportedSchemaVersion`] before `plan` runs.
    /// The plan must answer exactly the request: the requested repository and
    /// prefixes, focus-only, and no path selection when none was requested.
    pub async fn plan_with_paths(
        &self,
        snapshot: &ResolutionSnapshot,
        projects: &[String],
        repositories: Option<&[String]>,
        paths: Option<&PathSelection>,
    ) -> Result<Planned> {
        check_snapshot(snapshot)?;
        if paths.is_some() {
            let described = self.describe().await?.result;
            let reported = described.schema_version();
            if reported < PATH_SELECTION_SCHEMA_VERSION {
                return Err(Error::UnsupportedSchemaVersion {
                    materializer: described.name,
                    reported,
                    needed: PATH_SELECTION_SCHEMA_VERSION,
                    feature: "path-prefix selections".to_string(),
                });
            }
        }
        let params = PlanParams {
            snapshot: snapshot.clone(),
            projects: projects.to_vec(),
            repositories: repositories.map(<[String]>::to_vec),
            paths: paths.cloned(),
        };
        let invoked: Invoked<Plan> = self.pure(Operation::Plan, &params).await?;
        let plan = invoked.result;
        let answered = match (paths, &plan.path_selection) {
            (None, None) => true,
            (Some(requested), Some(planned)) => {
                planned.repository == requested.repository
                    && planned.prefixes == requested.prefixes
                    && planned.isolation == PathIsolation::FocusOnly
            }
            _ => false,
        };
        if !answered {
            return Err(Error::MalformedResponse {
                operation: Operation::Plan,
                reason: format!(
                    "the plan's path selection {:?} does not answer the request {paths:?}",
                    plan.path_selection
                ),
            });
        }
        if let Some(planned) = &plan.path_selection {
            // The build inputs name directories a sparse working tree is
            // restricted to: each must be a path inside the repository,
            // listed once, and not already covered by a prefix.
            let inside = |path: &str, prefix: &str| {
                let prefix = prefix.strip_suffix('/').unwrap_or(prefix);
                path == prefix || path.starts_with(&format!("{prefix}/"))
            };
            let sorted_unique = planned.inputs.windows(2).all(|pair| pair[0] < pair[1]);
            let bad: Vec<&String> = planned
                .inputs
                .iter()
                .filter(|input| {
                    crate::validate::classify_path(input).is_err()
                        || input.ends_with('/')
                        || planned.prefixes.iter().any(|prefix| inside(input, prefix))
                })
                .collect();
            if !sorted_unique || !bad.is_empty() {
                return Err(Error::MalformedResponse {
                    operation: Operation::Plan,
                    reason: format!(
                        "the plan's path selection reports build inputs {:?} that are not \
                         sorted, unique paths inside the repository outside every prefix \
                         (offending: {bad:?})",
                        planned.inputs
                    ),
                });
            }
        }
        Ok(Planned {
            plan,
            isolation: invoked.isolation.unwrap_or(Isolation::Unconfined),
        })
    }

    /// Judge `plan` for `destination`. Nothing is written.
    ///
    /// A symlinked destination, or one that is not a directory, is refused
    /// here. Whether it is empty is judged by [`materialize`](Self::materialize)
    /// right before it invokes the materializer, after it has looked up the
    /// invocation key: a destination this key already published is the
    /// idempotent retry, not an occupied destination.
    pub fn authorize(
        &self,
        plan: &Plan,
        snapshot: &ResolutionSnapshot,
        projects: &[String],
        repositories: Option<&[String]>,
        granted_repositories: Option<BTreeSet<String>>,
        destination: &Path,
    ) -> Result<AuthorizedPlan> {
        let destination = absolute(destination)?;
        match check_destination(&destination) {
            Ok(_) | Err(crate::validate::DestinationError::NotEmpty(_)) => {}
            Err(error) => return Err(error.into()),
        }
        let authorization = PlanAuthorization {
            snapshot_id: snapshot.id.clone(),
            projects: projects.to_vec(),
            repositories: repositories.map(<[String]>::to_vec),
            granted_repositories,
            granted_capabilities: self.granted_capabilities(),
            destination: destination.clone(),
        };
        validate_plan(plan, &authorization).map_err(|refusals| Error::PlanRefused { refusals })?;
        Ok(AuthorizedPlan {
            digest: crate::canonical::plan_digest(plan),
            plan: plan.clone(),
            destination,
        })
    }

    /// Materialize an authorized plan under `key`. See the module docs.
    pub async fn materialize(
        &self,
        authorized: &AuthorizedPlan,
        key: &InvocationKey,
        cancel: Option<&CancelToken>,
    ) -> Result<Materialized> {
        let store = InvocationStore::new(&self.dirs.state_dir);
        // Held until this attempt is over: a concurrent preparer with the same
        // key waits here and then takes the published (or failed) record.
        let _lock = store.lock(key).await?;
        let destination = authorized.destination.clone();
        let record = |state: InvocationState| InvocationRecord {
            key: key.as_str().to_string(),
            materializer: self.client.descriptor().id.clone(),
            plan_digest: authorized.digest.clone(),
            destination: destination.clone(),
            state,
        };

        if let Some(previous) = store.load(key)? {
            if previous.plan_digest != authorized.digest || previous.destination != destination {
                return Err(Error::InvocationKeyConflict {
                    key: key.to_string(),
                    detail: format!(
                        "it was used for plan {} into {}",
                        previous.plan_digest,
                        previous.destination.display()
                    ),
                });
            }
            match previous.state {
                InvocationState::Published { result } => {
                    if self.published_intact(authorized, &result) {
                        return Ok(Materialized {
                            result,
                            destination,
                            key: key.clone(),
                            invoked: false,
                        });
                    }
                    // The published destination is gone or changed: a fresh
                    // attempt (refused below if the destination is not empty).
                }
                InvocationState::Verified { staging, result } => {
                    // Interrupted between verification and its record of
                    // publication: finish whichever half did not happen. The
                    // staging directory is verified again first — it may have
                    // changed while no preparer was watching it.
                    let staged = is_staging_of(&staging, &destination)
                        && std::fs::symlink_metadata(&staging).is_ok_and(|meta| meta.is_dir())
                        && compare_result(&authorized.plan, &result).is_empty()
                        && inspect_layout(&staging, &authorized.plan, &result).is_empty();
                    if staged && check_destination(&destination).is_ok() {
                        self.publish(&staging, &destination)?;
                    }
                    if self.published_intact(authorized, &result) {
                        store.save(&record(InvocationState::Published {
                            result: result.clone(),
                        }))?;
                        return Ok(Materialized {
                            result,
                            destination,
                            key: key.clone(),
                            invoked: false,
                        });
                    }
                    discard_staging(&staging, &destination);
                }
                InvocationState::Started { staging } => discard_staging(&staging, &destination),
                InvocationState::Failed { .. } => {}
            }
        }

        // Refused before invocation: an existing non-empty destination.
        check_destination(&destination)?;
        let parent = destination
            .parent()
            .ok_or_else(|| Error::io("the destination has no parent", &destination, "-"))?;
        std::fs::create_dir_all(parent).map_err(|e| Error::io("cannot create", parent, e))?;
        let staging = new_staging(&destination, key)?;
        store.save(&record(InvocationState::Started {
            staging: staging.clone(),
        }))?;

        self.report(PreparerEffect::Materialize);
        let outcome = self.run_materialize(authorized, key, &staging, cancel).await;
        let result = match outcome {
            Ok(result) => result,
            Err(error) => {
                discard_staging(&staging, &destination);
                // A cancelled attempt keeps its `started` record, exactly as a
                // killed preparer would leave it; the next attempt cleans up.
                if !matches!(error, Error::Cancelled { .. }) {
                    store.save(&record(InvocationState::Failed {
                        reason: error.to_string(),
                    }))?;
                }
                return Err(error);
            }
        };
        store.save(&record(InvocationState::Verified {
            staging: staging.clone(),
            result: result.clone(),
        }))?;
        if cancel.is_some_and(CancelToken::is_cancelled) {
            discard_staging(&staging, &destination);
            return Err(Error::Cancelled {
                operation: Operation::Materialize,
            });
        }
        self.publish(&staging, &destination)?;
        store.save(&record(InvocationState::Published {
            result: result.clone(),
        }))?;
        Ok(Materialized {
            result,
            destination,
            key: key.clone(),
            invoked: true,
        })
    }

    /// Invoke `materialize` into `staging` and verify what it did.
    async fn run_materialize(
        &self,
        authorized: &AuthorizedPlan,
        key: &InvocationKey,
        staging: &Path,
        cancel: Option<&CancelToken>,
    ) -> Result<MaterializeResult> {
        let params = MaterializeParams {
            plan: authorized.plan.clone(),
            destination: staging.display().to_string(),
            invocation_key: key.as_str().to_string(),
        };
        // Confined, the staging directory is the only writable path and the
        // cache is readable; credentials are released for the authorized
        // plan's repositories only.
        let grants = self
            .options
            .credentials
            .as_ref()
            .map(|release| release.grants_for_plan(&authorized.plan))
            .unwrap_or_default();
        let cache = self.cache_dir();
        let readable = if cache.is_dir() {
            vec![cache]
        } else {
            Vec::new()
        };
        let (confinement, broker) =
            self.fetch_confinement(staging.to_path_buf(), readable, grants)?;
        let outcome =
            self.client.invoke(Operation::Materialize, &params, &confinement, cancel).await;
        self.report_refusals(broker.as_ref());
        let invoked: Invoked<MaterializeResult> = outcome?;
        let result = invoked.result;
        let mut mismatches = compare_result(&authorized.plan, &result);
        mismatches.extend(inspect_layout(staging, &authorized.plan, &result));
        if !mismatches.is_empty() {
            return Err(Error::ResultMismatch { mismatches });
        }
        Ok(result)
    }

    /// Whether the destination still holds exactly the published result.
    fn published_intact(&self, authorized: &AuthorizedPlan, result: &MaterializeResult) -> bool {
        authorized.destination.is_dir()
            && compare_result(&authorized.plan, result).is_empty()
            && inspect_layout(&authorized.destination, &authorized.plan, result).is_empty()
    }

    /// Rename `staging` onto `destination` and make the rename durable.
    ///
    /// On Unix the rename itself is the final check: rename(2) replaces an
    /// empty directory atomically and fails on a non-empty one (`ENOTEMPTY`)
    /// or a symlink or file (`ENOTDIR`) — it never follows a link — so a
    /// destination changed after [`check_destination`] cannot be overwritten
    /// or redirected. Windows cannot rename onto an existing directory, so
    /// there an empty one is removed first.
    fn publish(&self, staging: &Path, destination: &Path) -> Result<()> {
        let state = check_destination(destination)?;
        if cfg!(not(unix)) && state == DestinationState::EmptyDirectory {
            std::fs::remove_dir(destination)
                .map_err(|e| Error::io("cannot replace", destination, e))?;
        }
        std::fs::rename(staging, destination)
            .map_err(|e| Error::io("cannot publish to", destination, e))?;
        if let Some(parent) = destination.parent() {
            sync_dir(parent)?;
        }
        Ok(())
    }
}

impl ProjectMaterializerPreparer {
    /// Report the credential requests `broker` refused, if any.
    #[cfg(unix)]
    fn report_refusals(&self, broker: Option<&Broker>) {
        if let Some(refused) = broker.map(|broker| broker.refused()).filter(|n| *n > 0) {
            self.report(PreparerEffect::CredentialsRefused(refused));
        }
    }

    /// No broker exists off Unix.
    #[cfg(not(unix))]
    fn report_refusals(&self, _broker: Option<&Broker>) {}
}

/// The credential broker of a confined fetch (none where there is no Unix
/// socket, and no sandbox either).
#[cfg(unix)]
type Broker = crate::credentials::CredentialBroker;
#[cfg(not(unix))]
type Broker = ();

#[cfg(unix)]
fn start_broker(release: &CredentialRelease, grants: &[CredentialGrant]) -> Result<Broker> {
    crate::credentials::CredentialBroker::start(release.source(), grants)
        .map_err(|e| Error::io("cannot start the credential broker in", "/tmp", e))
}

#[cfg(not(unix))]
fn start_broker(_release: &CredentialRelease, _grants: &[CredentialGrant]) -> Result<Broker> {
    Err(Error::Unsupported(
        "no credential broker for confined fetches on this platform".to_string(),
    ))
}

/// The local directory a source repository names (an absolute path or a
/// `file://` URL), which a confined `resolve` must read; nothing for a remote
/// URL.
fn local_location(repository: &str) -> Vec<PathBuf> {
    let path = match repository.strip_prefix("file://") {
        Some(rest) => PathBuf::from(rest),
        None => PathBuf::from(repository),
    };
    if path.is_absolute() {
        vec![path]
    } else {
        Vec::new()
    }
}

/// The snapshot's ID must be its content address.
fn check_snapshot(snapshot: &ResolutionSnapshot) -> Result<()> {
    let computed =
        crate::canonical::snapshot_id(&snapshot.materializer, &snapshot.source, &snapshot.data);
    if computed != snapshot.id {
        return Err(Error::SnapshotAddressMismatch {
            claimed: snapshot.id.clone(),
            computed,
        });
    }
    Ok(())
}

/// The staging directory prefix of `destination`: a hidden sibling, so the
/// final rename stays on one filesystem.
fn staging_prefix(destination: &Path) -> String {
    let name = destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(".{name}.ah-materialize-")
}

fn new_staging(destination: &Path, key: &InvocationKey) -> Result<PathBuf> {
    let parent = destination.parent().expect("checked by the caller");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let staging = parent.join(format!(
        "{}{}-{nanos}",
        staging_prefix(destination),
        key.as_str()
    ));
    std::fs::create_dir(&staging).map_err(|e| Error::io("cannot create", &staging, e))?;
    Ok(staging)
}

/// Whether `staging` names a staging directory of `destination`: a sibling
/// carrying the staging prefix.
fn is_staging_of(staging: &Path, destination: &Path) -> bool {
    staging.parent() == destination.parent()
        && staging
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(&staging_prefix(destination)))
}

/// Remove a staging directory this preparer created for `destination`, and
/// nothing else: the path must be a sibling of the destination carrying the
/// staging prefix.
fn discard_staging(staging: &Path, destination: &Path) {
    if is_staging_of(staging, destination)
        && std::fs::symlink_metadata(staging).is_ok_and(|meta| meta.is_dir())
    {
        if let Err(error) = std::fs::remove_dir_all(staging) {
            tracing::warn!(staging = %staging.display(), %error, "cannot remove a staging directory");
        }
    }
}

/// `path` made absolute against the current directory, without resolving
/// symlinks (a symlinked destination must stay visible to the checks).
fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|e| Error::io("cannot make absolute", path, e))
}
