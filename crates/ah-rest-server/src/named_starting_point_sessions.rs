// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sessions launched from a named starting point (campaign milestone NSP5;
//! `specs/Named-Starting-Points.md` § "Eligibility at admission (NSP5)").
//!
//! A launch names one in `executionProfile.namedStartingPoint`. Then:
//!
//! 1. **Admission** ([`crate::admission::admit`]) reads the current
//!    publication of the starting point (`[named-starting-points]`, the
//!    organization's preparation state, the key `(workspace, name,
//!    environment, tracked)`) and the dependency edges of its closure, planned
//!    from the publication's recorded resolution snapshot
//!    ([`NamedSessions::admission_facts`]); it offers the largest admissible
//!    selection (`ah_execution_profiles::contraction_offer`), resolves the
//!    repository LLM policy (RAR3) over it with any inherited history, and
//!    seals the contraction record (`ah_named_starting_points::plan_contraction`)
//!    into the contract.
//! 2. **Dispatch** (`crate::executor`) prepares the session through
//!    `Preparer::start_session` from the record stored in the admitted
//!    contract ([`NamedSessions::prepare_session`]): a copy-on-write instance
//!    of the publication's baseline (or a contracted baseline) whose session
//!    root becomes the session's workspace.
//! 3. **Release** ends the instance ([`NamedSessions::end_session`]).
//!
//! The preparer, its cache backend and the copy-on-write provider run on a
//! blocking thread with a runtime of their own (the preparer is not `Send`),
//! as the maintenance worker runs them
//! (`crate::named_starting_point_maintenance`).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::sandbox::SandboxKind;
use ah_execution_profiles::preparation::local_remote_paths;
use ah_named_starting_points::prepare::{TRACKED_REFERENCE, shipped_backend};
use ah_named_starting_points::stale::redact_user_information;
use ah_named_starting_points::{
    ClosurePlan, PreparationState, Preparer, Publication, SessionStart, UpdaterKey,
};
use ah_project_materializer::registry::ProjectMaterializerDescriptor;
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer,
};
use ah_rest_api_contract::ContractContraction;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use ah_session_subset::ZfsDaemonProvider;
use ah_session_subset::{CowProvider, ExecutorPlacement, SessionSubsetStore};

use crate::config::DeploymentMode;
use crate::state::AppState;
use crate::workspace_materializers::builtin_plain_git;

/// How long an instance lease of the snapshots provider lasts: a crashed
/// session's instance is reclaimed by the daemon's reaper after it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const PROVIDER_LEASE_SECS: u64 = 3600;

/// What admission reads about a named starting point.
#[derive(Clone, Debug)]
pub struct AdmissionFacts {
    /// The key's current publication.
    pub publication: Publication,
    /// Its closure's dependency edges and remotes.
    pub plan: ClosurePlan,
}

/// The server's access to named starting-point sessions.
#[derive(Clone, Debug)]
pub struct NamedSessions {
    state_dir: PathBuf,
    environment: String,
    materializer: ProjectMaterializerDescriptor,
    dirs: PreparerDirs,
}

impl NamedSessions {
    /// The server's named starting points, or why a launch from one cannot
    /// be served here (no `[named-starting-points]`, a multi-tenant server,
    /// no project materializer directory or `ah` executable: the same
    /// conditions under which no starting point is prepared).
    pub fn from_state(state: &AppState) -> Result<Self, String> {
        Self::from_config(&state.config)
    }

    /// [`Self::from_state`] for a server configured by `server`.
    pub fn from_config(server: &crate::config::ServerConfig) -> Result<Self, String> {
        let config = server.named_starting_points.as_ref().ok_or_else(|| {
            "this server keeps no named starting points ([named-starting-points] is not \
             configured)"
                .to_string()
        })?;
        if matches!(server.deployment_mode, DeploymentMode::MultiTenant) {
            return Err("a multi-tenant server prepares no named starting points".to_string());
        }
        let base = crate::handlers::execution_profiles::preparer_base_of(server).ok_or_else(|| {
            "the server has no project materializer directory to read workspace resolutions from"
                .to_string()
        })?;
        let materializer = builtin_plain_git().ok_or_else(|| {
            "the server cannot find its `ah` executable, which serves the plain Git materializer"
                .to_string()
        })?;
        Ok(Self {
            state_dir: config.state_dir.clone(),
            environment: config.environment.clone(),
            materializer,
            dirs: PreparerDirs {
                cache_dir: base.join("cache"),
                state_dir: base.join("state"),
            },
        })
    }

    /// The updater key of starting point `name` of `workspace` served to
    /// sessions here: its tracked-ref publication for the server's
    /// environment.
    pub fn key(&self, workspace: &str, name: &str) -> Result<UpdaterKey, String> {
        UpdaterKey::new(workspace, name, &self.environment, TRACKED_REFERENCE)
            .map_err(|error| error.to_string())
    }

    /// The preparation state of organization `org_id`.
    fn org_root(&self, org_id: &str) -> Result<PathBuf, String> {
        crate::named_starting_point_maintenance::tenant_root(&self.state_dir, org_id)
    }

    /// The current publication of `key` and its closure's plan.
    pub async fn admission_facts(
        &self,
        org_id: &str,
        key: &UpdaterKey,
    ) -> Result<AdmissionFacts, String> {
        self.on_preparer(
            org_id,
            key,
            Vec::new(),
            false,
            |preparer, publication| async move {
                let plan = preparer
                    .closure_dependencies(&publication)
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(AdmissionFacts { publication, plan })
            },
        )
        .await
    }

    /// Prepare session `session_id` from `key`'s publication exactly as
    /// `contraction` (the record of its admitted contract) says; its session
    /// root, which becomes the session's workspace.
    pub async fn prepare_session(
        &self,
        org_id: &str,
        key: &UpdaterKey,
        contraction: &ContractContraction,
        session_id: &str,
    ) -> Result<PathBuf, String> {
        // The rebuild path materializes the remaining selection: the
        // confined fetches may read the closure's local remotes (a
        // single-tenant server's membership is its operator's), which the
        // plan names.
        let facts = self.admission_facts(org_id, key).await?;
        let readable = local_remote_paths(facts.plan.remotes.iter().map(String::as_str));
        let record = contraction.clone();
        let session = session_id.to_string();
        let start_key = key.clone();
        self.on_preparer(
            org_id,
            key,
            readable,
            true,
            move |preparer, _publication| {
                async move {
                    let prepared = preparer
                        .start_session(&SessionStart {
                            key: &start_key,
                            contraction: &record,
                            session_id: session,
                            // The server's executor is a hosted executor: the
                            // selection is an access boundary.
                            placement: ExecutorPlacement::Hosted,
                            backend: SandboxKind::Local,
                            host_os: std::env::consts::OS.to_string(),
                        })
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok(prepared.view.session_root().to_path_buf())
                }
            },
        )
        .await
    }

    /// End session `session_id`'s instance (and the contracted baseline no
    /// other session uses). `Ok(false)` when it has none.
    pub async fn end_session(
        &self,
        org_id: &str,
        key: &UpdaterKey,
        contraction: &ContractContraction,
        session_id: &str,
    ) -> Result<bool, String> {
        let record = contraction.clone();
        let session = session_id.to_string();
        let end_key = key.clone();
        self.on_preparer(
            org_id,
            key,
            Vec::new(),
            true,
            move |preparer, _publication| async move {
                preparer
                    .end_session_of(&end_key, &session, &record)
                    .map_err(|error| error.to_string())
            },
        )
        .await
    }

    /// Run `work` with a preparer over `org_id`'s state and `key`'s current
    /// publication, on a blocking thread with a runtime of its own.
    /// `copy_on_write`: whether the snapshots daemon's provider is attached
    /// (sessions need it; planning does not).
    async fn on_preparer<T, F, Fut>(
        &self,
        org_id: &str,
        key: &UpdaterKey,
        readable: Vec<PathBuf>,
        copy_on_write: bool,
        work: F,
    ) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(Preparer, Publication) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, String>>,
    {
        let root = self.org_root(org_id)?;
        let materializer = self.materializer.clone();
        let dirs = self.dirs.clone();
        let key = key.clone();
        let tenant = org_id.to_string();
        let outcome = tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("cannot start the preparation runtime: {error}"))?;
            runtime.block_on(async move {
                let (preparer, publication) = open_preparer(
                    &root,
                    &key,
                    materializer,
                    dirs,
                    readable,
                    copy_on_write,
                    tenant,
                )?;
                work(preparer, publication).await
            })
        })
        .await
        .map_err(|error| format!("the preparation thread failed: {error}"))?;
        // Git and materializer errors may quote a remote with credentials.
        outcome.map_err(|error| redact_user_information(&error))
    }
}

/// A preparer over the state at `root` with the backend of `key`'s current
/// publication, and that publication.
fn open_preparer(
    root: &Path,
    key: &UpdaterKey,
    materializer: ProjectMaterializerDescriptor,
    dirs: PreparerDirs,
    readable: Vec<PathBuf>,
    copy_on_write: bool,
    tenant: String,
) -> Result<(Preparer, Publication), String> {
    let state = PreparationState::open(root).map_err(|error| error.to_string())?;
    let publication =
        state.publication(key).map_err(|error| error.to_string())?.ok_or_else(|| {
            format!(
                "starting point {} of workspace {} has no current publication for environment {} \
             (it is not defined, or not prepared yet)",
                key.starting_point, key.workspace, key.environment
            )
        })?;
    let backend =
        shipped_backend(&state, publication.backend.mode).map_err(|error| error.to_string())?;
    // `ZfsDaemonProvider` is the only `CowProvider` implemented so far, and
    // it is `#[cfg(any(target_os = "linux", target_os = "macos"))]`-gated in
    // `ah-session-subset` (see its module doc's "Known defect": session subsets
    // are not yet wired to the platform's real providers, so a host without
    // the ZFS daemon client — Windows included — takes the fallback path
    // below regardless of what the caller asked for).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let provider: Option<Arc<dyn CowProvider>> = if copy_on_write {
        let owner = std::env::var("AH_DEPLOYMENT_ID")
            .ok()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| "ah-local".to_string());
        Some(Arc::new(ZfsDaemonProvider::new(
            ah_fs_snapshots_daemon::client::DaemonClient::new(),
            owner,
            PROVIDER_LEASE_SECS,
        )))
    } else {
        None
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let provider: Option<Arc<dyn CowProvider>> = {
        // No `CowProvider` exists for this platform yet, so a caller's
        // request is honored the same way a request without one is: the
        // fallback path in `SessionSubsetStore::new` below.
        let _ = copy_on_write;
        None
    };
    let views = SessionSubsetStore::new(state.subsets_dir(), provider)
        .map_err(|error| error.to_string())?;
    let client = ProjectMaterializerClient::new(materializer)
        .map_err(|error| format!("cannot use the plain Git materializer: {error}"))?;
    let options = PreparerOptions {
        isolation: Isolation::Sandbox,
        fall_back_to_unconfined: false,
        fetch_isolation: Isolation::Sandbox,
        readable_paths: readable,
        ..PreparerOptions::default()
    };
    let preparer = Preparer::new(
        state,
        ProjectMaterializerPreparer::new(client, dirs, options),
        Box::new(backend),
        views,
        tenant,
    );
    Ok((preparer, publication))
}
