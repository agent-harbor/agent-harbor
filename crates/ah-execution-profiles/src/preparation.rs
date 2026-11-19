// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side preparation under an admitted contract (milestone WA3).
//!
//! Admission plans a launch's dependency closure purely, from the recorded
//! resolution snapshot, and seals it into the contract together with the
//! credential references released to materialization
//! (`ContractGrants::materialization_credentials`). Preparing the session's
//! workspace is the first step that fetches, so it runs through the confined
//! project-materializer preparer of WA5 with exactly what the contract holds
//! (`specs/Workspace-Repositories.md` § "Server-side preparation under the
//! admitted contract", § "Isolation of each operation"):
//!
//! - `materialize` is sandboxed ([`Isolation::Sandbox`] for both the pure
//!   operations and the fetches); only the interactive
//!   `ah workspace materialize` may fetch unconfined, never a server;
//! - nothing is resolved again: the snapshot the contract recorded
//!   (`ContractClosure::snapshot_id`) is read from the preparer's snapshot
//!   record, verified against its content address, and planned purely; the
//!   plan must be exactly the contract's closure at its pinned commits;
//! - `materialize` fetches only the closure's repositories, and the preparer's
//!   [`CredentialRelease`] is the contract's `materialization_credentials`
//!   and nothing else, scoped by the broker to the authorized plan's
//!   repositories, so a repository outside the closure is never fetched (and
//!   needs no credential), and a closure repository whose reference the
//!   contract does not release cannot be fetched with a credential;
//! - the preparer verifies the materialized result against the plan (each
//!   repository's `HEAD` at its pinned commit), so a pinned commit the remote
//!   no longer serves refuses the preparation.
//!
//! Re-resolving the membership at dispatch was the earlier design; it fetched
//! every member repository, so a credentialed repository outside the closure
//! made a complete contract unpreparable (decided 2026-11-14; see the spec
//! section above).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_project_materializer::protocol::{Plan, ResolutionSnapshot};
use ah_project_materializer::snapshots::SnapshotStore;
use ah_project_materializer::{
    CredentialRelease, CredentialSource, EffectObserver, InvocationKey, Isolation, PreparerOptions,
    ProjectMaterializerError, ProjectMaterializerPreparer,
};
use ah_rest_api_contract::execution_profiles::{ContractClosure, ExecutionContract};

/// Why a contract's workspace could not be prepared.
#[derive(Debug, thiserror::Error)]
pub enum ContractPreparationError {
    /// The contract names no dependency closure, so there is nothing to
    /// prepare from it.
    #[error("the execution contract pins no dependency closure")]
    NoClosure,
    /// The resolution snapshot the contract was planned from is not recorded.
    #[error(
        "the resolution snapshot {0} the contract was planned from is not recorded for materializer {1}"
    )]
    NoSnapshot(String, String),
    /// The recorded snapshot or its plan differs from what the contract
    /// pinned, or the preparer is not one a server may prepare with.
    #[error("the workspace no longer matches its admitted contract: {0}")]
    Diverged(String),
    /// The preparer failed (a refusal, a confined fetch that failed, a result
    /// that does not match the plan, ...).
    #[error(transparent)]
    Preparer(#[from] ProjectMaterializerError),
}

/// A workspace prepared for an admitted contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedContractWorkspace {
    /// Where the closure was materialized.
    pub destination: PathBuf,
    /// The snapshot the materialization planned from (the contract's).
    pub snapshot_id: String,
    /// The closure, id → commit.
    pub repositories: BTreeMap<String, String>,
}

/// The preparer policy for a server preparing `contract`'s workspace: both
/// operation classes confined, the credentials the contract releases to
/// materialization (from `credentials`), `readable_paths` the local remotes
/// the server trusts.
pub fn contract_preparer_options(
    contract: &ExecutionContract,
    credentials: Arc<dyn CredentialSource>,
    readable_paths: Vec<PathBuf>,
    observer: Option<EffectObserver>,
) -> PreparerOptions {
    PreparerOptions {
        isolation: Isolation::Sandbox,
        fall_back_to_unconfined: false,
        fetch_isolation: Isolation::Sandbox,
        readable_paths,
        credentials: Some(CredentialRelease::new(
            credentials,
            contract.grants.materialization_credentials.iter().cloned(),
        )),
        observer,
        ..PreparerOptions::default()
    }
}

/// The local remotes (a local path or `file://` URL) of the closure's
/// repositories in the recorded snapshot's plan of `contract`, with the
/// object directories their alternates name.
///
/// `materialize` fetches only the closure, so a confined `materialize` must
/// be able to read each of its local remotes. A single-tenant server, whose
/// repositories are its operator's, trusts them
/// ([`PreparerOptions::readable_paths`]); a multi-tenant server never does,
/// since a tenant's `file://` URL would otherwise read the server's own
/// files. `preparer` is used for the pure `plan` only, so one built without
/// readable paths serves.
pub async fn local_remotes(
    preparer: &ProjectMaterializerPreparer,
    contract: &ExecutionContract,
) -> Result<Vec<PathBuf>, ContractPreparationError> {
    let closure = contract.closure.as_ref().ok_or(ContractPreparationError::NoClosure)?;
    let recorded = recorded_snapshot(preparer, closure)?;
    let plan = preparer.plan(&recorded, &closure.projects, None).await?.plan;
    Ok(local_remote_paths(
        plan.repositories.iter().map(|repository| repository.url.as_str()),
    ))
}

/// The local remotes among `urls` (a local path or `file://` URL), with the
/// object directories their alternates name, sorted and without repeats.
/// What a confined fetch of those remotes must be able to read; a URL that
/// names no local path contributes nothing. Shared by contract preparation
/// ([`local_remotes`]) and the REST server's named starting-point
/// maintenance, which re-resolves a workspace source confined.
pub fn local_remote_paths<'a>(urls: impl IntoIterator<Item = &'a str>) -> Vec<PathBuf> {
    let mut paths = BTreeSet::new();
    for url in urls {
        let Some(path) = local_path(url) else {
            continue;
        };
        for alternate in alternates_of(&path) {
            paths.insert(alternate);
        }
        paths.insert(path);
    }
    paths.into_iter().collect()
}

/// The absolute path a local remote URL names: `file://<path>` or a bare
/// absolute path.
fn local_path(url: &str) -> Option<PathBuf> {
    let path = PathBuf::from(url.strip_prefix("file://").unwrap_or(url));
    path.is_absolute().then_some(path)
}

/// The absolute object directories `repository`'s alternates name (bare or
/// not), if any. Relative entries are skipped: a confined Git reading them
/// fails, as it should for a layout the server does not vouch for.
fn alternates_of(repository: &Path) -> Vec<PathBuf> {
    let candidates = [
        repository.join("objects/info/alternates"),
        repository.join(".git/objects/info/alternates"),
    ];
    candidates
        .iter()
        .filter_map(|file| std::fs::read_to_string(file).ok())
        .flat_map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The snapshot `closure` was planned from, as the preparer recorded it
/// (verified against its content address by the store), which must be of
/// the closure's workspace source commit.
fn recorded_snapshot(
    preparer: &ProjectMaterializerPreparer,
    closure: &ContractClosure,
) -> Result<ResolutionSnapshot, ContractPreparationError> {
    let snapshot = SnapshotStore::new(&preparer.dirs().state_dir)
        .get(&closure.snapshot_id)?
        .ok_or_else(|| {
            ContractPreparationError::NoSnapshot(
                closure.snapshot_id.clone(),
                closure.materializer.clone(),
            )
        })?;
    if snapshot.source.commit != closure.source_commit {
        return Err(ContractPreparationError::Diverged(format!(
            "the recorded snapshot {} is of workspace commit {}, the contract pinned {}",
            snapshot.id, snapshot.source.commit, closure.source_commit
        )));
    }
    Ok(snapshot)
}

/// Materialize `contract`'s closure into `destination` through `preparer`,
/// which must have been built with [`contract_preparer_options`] for the same
/// contract (see the module docs). Nothing is resolved: the contract's
/// recorded snapshot is planned and materialized.
pub async fn prepare_contract_workspace(
    preparer: &ProjectMaterializerPreparer,
    contract: &ExecutionContract,
    destination: &Path,
) -> Result<PreparedContractWorkspace, ContractPreparationError> {
    if preparer.fetch_isolation() != Isolation::Sandbox {
        return Err(ContractPreparationError::Diverged(
            "a server prepares only through a confined preparer".to_string(),
        ));
    }
    let closure = contract.closure.as_ref().ok_or(ContractPreparationError::NoClosure)?;
    let materializer = &preparer.client().descriptor().id;
    if *materializer != closure.materializer {
        return Err(ContractPreparationError::Diverged(format!(
            "the contract's closure was planned by materializer {}, this preparer runs {}",
            closure.materializer, materializer
        )));
    }
    let recorded = recorded_snapshot(preparer, closure)?;
    let plan = preparer.plan(&recorded, &closure.projects, None).await?.plan;
    check_plan_matches(closure, &plan)?;
    let granted = contract
        .grants
        .repositories
        .as_ref()
        .map(|repos| repos.iter().cloned().collect::<BTreeSet<_>>());
    let authorized = preparer.authorize(
        &plan,
        &recorded,
        &closure.projects,
        None,
        granted,
        destination,
    )?;
    let key = InvocationKey::derived(authorized.digest(), authorized.destination());
    let materialized = preparer.materialize(&authorized, &key, None).await?;
    Ok(PreparedContractWorkspace {
        destination: materialized.destination,
        snapshot_id: recorded.id,
        repositories: plan.repositories.iter().map(|r| (r.id.clone(), r.commit.clone())).collect(),
    })
}

/// The plan's closure must be exactly the contract's (no repository added,
/// none missing), each repository at its pinned commit.
fn check_plan_matches(
    closure: &ContractClosure,
    plan: &Plan,
) -> Result<(), ContractPreparationError> {
    let pinned: BTreeMap<&str, &str> = closure
        .repositories
        .iter()
        .map(|r| (r.id.as_str(), r.commit.as_str()))
        .collect();
    let planned: BTreeMap<&str, &str> =
        plan.repositories.iter().map(|r| (r.id.as_str(), r.commit.as_str())).collect();
    if pinned != planned {
        return Err(ContractPreparationError::Diverged(format!(
            "the closure planned now is {planned:?}, the contract pinned {pinned:?}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! The refusals [`prepare_contract_workspace`] decides before it invokes
    //! a materializer, and the policy [`contract_preparer_options`] builds.
    //!
    //! No mock: the materializer's argv (this test binary) is never run —
    //! every case is decided before an invocation, and one that reached it
    //! would fail with a protocol error, not the asserted refusal — and the
    //! snapshot record is the
    //! real [`SnapshotStore`] in a temporary state directory. The refusals
    //! that need a real materializer and a real Git remote (a pinned commit
    //! the remote no longer serves, a credential the broker refuses, a fetch
    //! confined to the closure) are in
    //! `crates/ah-git-materializer/tests/wa3_contract_preparation.rs`, which
    //! has the plain Git adapter's binary.

    use super::*;
    use ah_project_materializer::canonical::snapshot_id;
    use ah_project_materializer::protocol::{
        ClosureReason, PROTOCOL_VERSION, PlannedRepository, ResolvedSource,
    };
    use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
    use ah_project_materializer::{
        PreparerDirs, ProjectMaterializerClient, RepositoryCredential, capability,
    };
    use ah_rest_api_contract::execution_profiles::{ContractGrants, ContractRepository};

    const COMMIT: &str = "1111111111111111111111111111111111111111";
    const PIN: &str = "2222222222222222222222222222222222222222";

    fn descriptor(id: &str) -> ProjectMaterializerDescriptor {
        ProjectMaterializerDescriptor {
            id: id.to_string(),
            // An existing executable (the client refuses one it cannot
            // find), never run: every case is decided before an invocation.
            argv: vec![std::env::current_exe().expect("test binary").display().to_string()],
            protocol_version: PROTOCOL_VERSION,
            config: None,
            required_capabilities: vec![
                capability::NETWORK_FETCH.to_string(),
                capability::CREDENTIALS_REPOSITORY.to_string(),
            ],
            origin: DescriptorOrigin::Builtin,
        }
    }

    fn snapshot(commit: &str) -> ResolutionSnapshot {
        let source = ResolvedSource {
            repository: "/workspace".to_string(),
            revision: "HEAD".to_string(),
            commit: commit.to_string(),
        };
        let data = serde_json::json!({ "pins": { "secret": PIN } });
        ResolutionSnapshot {
            id: snapshot_id("plain-git", &source, &data),
            materializer: "plain-git".to_string(),
            source,
            data,
        }
    }

    fn contract(snapshot: &ResolutionSnapshot, released: &[&str]) -> ExecutionContract {
        ExecutionContract {
            schema_version: 1,
            profile: None,
            profile_revision: None,
            fields: Default::default(),
            workspace: None,
            sandbox: None,
            closure: Some(ContractClosure {
                materializer: "plain-git".to_string(),
                snapshot_id: snapshot.id.clone(),
                source_commit: COMMIT.to_string(),
                projects: vec!["vault".to_string()],
                repositories: vec![ContractRepository {
                    id: "secret".to_string(),
                    path: "secret".to_string(),
                    commit: PIN.to_string(),
                    reasons: vec!["project vault".to_string()],
                }],
            }),
            grants: ContractGrants {
                materialization_credentials: released.iter().map(|r| r.to_string()).collect(),
                ..ContractGrants::default()
            },
            launch_slot: None,
            llm_policy: None,
            contraction: None,
            policy_revision: String::new(),
        }
    }

    #[derive(Debug)]
    struct Store;

    impl CredentialSource for Store {
        fn credential(&self, _reference: &str) -> Option<RepositoryCredential> {
            Some(RepositoryCredential {
                username: "bot".to_string(),
                secret: "secret".to_string(),
            })
        }
    }

    /// A preparer for `id` over `state`, built as the server builds it.
    fn preparer(
        id: &str,
        state: &Path,
        contract: &ExecutionContract,
        fetch_isolation: Isolation,
    ) -> ProjectMaterializerPreparer {
        let mut options = contract_preparer_options(contract, Arc::new(Store), Vec::new(), None);
        options.fetch_isolation = fetch_isolation;
        ProjectMaterializerPreparer::new(
            ProjectMaterializerClient::new(descriptor(id)).expect("client"),
            PreparerDirs {
                cache_dir: state.join("cache"),
                state_dir: state.to_path_buf(),
            },
            options,
        )
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    /// The error `prepare_contract_workspace` returns, with nothing written
    /// at `destination`.
    fn refusal(
        preparer: &ProjectMaterializerPreparer,
        contract: &ExecutionContract,
        destination: &Path,
    ) -> ContractPreparationError {
        let error = runtime()
            .block_on(prepare_contract_workspace(preparer, contract, destination))
            .expect_err("refused");
        assert!(!destination.exists(), "a refusal writes nothing: {error}");
        error
    }

    #[test]
    fn the_policy_is_confined_and_releases_exactly_the_contract_credentials() {
        let snapshot = snapshot(COMMIT);
        let contract = contract(&snapshot, &["acme-git"]);
        let options = contract_preparer_options(&contract, Arc::new(Store), Vec::new(), None);
        assert_eq!(options.isolation, Isolation::Sandbox);
        assert_eq!(options.fetch_isolation, Isolation::Sandbox);
        assert!(!options.fall_back_to_unconfined);
        let release = options.credentials.expect("a release");
        assert_eq!(
            release.released().iter().cloned().collect::<Vec<_>>(),
            vec!["acme-git".to_string()]
        );

        // The broker's grants for the authorized plan are the closure's
        // repositories whose reference is released: `vault2` (outside the
        // contract's release) gets none even though the store holds it.
        let planned = |id: &str, credential: &str| PlannedRepository {
            id: id.to_string(),
            path: id.to_string(),
            url: format!("https://git.example.invalid/{id}.git"),
            git_ref: None,
            commit: PIN.to_string(),
            depends_on: Vec::new(),
            reasons: vec![ClosureReason::Selected],
            credential: Some(credential.to_string()),
            track: Vec::new(),
        };
        let plan = Plan {
            snapshot_id: snapshot.id.clone(),
            projects: vec!["vault".to_string()],
            catalog: Vec::new(),
            repositories: vec![
                planned("secret", "acme-git"),
                planned("vault2", "other-ref"),
            ],
            build_inputs: Vec::new(),
            required_credentials: Vec::new(),
            required_capabilities: Vec::new(),
            path_selection: None,
        };
        let grants = release.grants_for_plan(&plan);
        assert_eq!(grants.len(), 1, "{grants:?}");
        assert_eq!(grants[0].reference, "acme-git");
        assert_eq!(grants[0].url, "https://git.example.invalid/secret.git");
    }

    #[test]
    fn an_unconfined_preparer_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let snapshot = snapshot(COMMIT);
        let contract = contract(&snapshot, &["acme-git"]);
        let preparer = preparer("plain-git", dir.path(), &contract, Isolation::Unconfined);
        let error = refusal(&preparer, &contract, &dir.path().join("out"));
        assert!(
            matches!(&error, ContractPreparationError::Diverged(why) if why.contains("confined")),
            "{error}"
        );
    }

    #[test]
    fn a_contract_without_a_closure_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let snapshot = snapshot(COMMIT);
        let mut contract = contract(&snapshot, &["acme-git"]);
        contract.closure = None;
        let preparer = preparer("plain-git", dir.path(), &contract, Isolation::Sandbox);
        let error = refusal(&preparer, &contract, &dir.path().join("out"));
        assert!(
            matches!(error, ContractPreparationError::NoClosure),
            "{error}"
        );
    }

    #[test]
    fn a_closure_planned_by_another_materializer_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let snapshot = snapshot(COMMIT);
        SnapshotStore::new(dir.path()).record("plain-git", &snapshot).expect("record");
        let contract = contract(&snapshot, &["acme-git"]);
        let preparer = preparer(
            "acme-materializer",
            dir.path(),
            &contract,
            Isolation::Sandbox,
        );
        let error = refusal(&preparer, &contract, &dir.path().join("out"));
        let message = error.to_string();
        assert!(
            matches!(error, ContractPreparationError::Diverged(_))
                && message.contains("plain-git")
                && message.contains("acme-materializer"),
            "{message}"
        );
    }

    #[test]
    fn an_unrecorded_snapshot_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let snapshot = snapshot(COMMIT);
        let contract = contract(&snapshot, &["acme-git"]);
        let preparer = preparer("plain-git", dir.path(), &contract, Isolation::Sandbox);
        let error = refusal(&preparer, &contract, &dir.path().join("out"));
        assert!(
            matches!(&error, ContractPreparationError::NoSnapshot(id, _) if *id == snapshot.id),
            "{error}"
        );
    }

    #[test]
    fn a_snapshot_of_another_source_commit_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        // Recorded and addressed correctly, but of another workspace commit
        // than the contract pinned (a contract naming the wrong snapshot).
        let other = snapshot("3333333333333333333333333333333333333333");
        SnapshotStore::new(dir.path()).record("plain-git", &other).expect("record");
        let contract = contract(&other, &["acme-git"]);
        let preparer = preparer("plain-git", dir.path(), &contract, Isolation::Sandbox);
        let error = refusal(&preparer, &contract, &dir.path().join("out"));
        assert!(
            matches!(&error, ContractPreparationError::Diverged(why) if why.contains(COMMIT)),
            "{error}"
        );
    }

    #[test]
    fn a_changed_snapshot_record_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let snapshot = snapshot(COMMIT);
        SnapshotStore::new(dir.path()).record("plain-git", &snapshot).expect("record");
        let hex = snapshot.id.strip_prefix("sha256:").expect("address");
        let path = dir.path().join("snapshots").join(format!("{hex}.json"));
        let mut tampered = snapshot.clone();
        tampered.data = serde_json::json!({ "pins": { "secret": "evil" } });
        std::fs::write(&path, serde_json::to_vec(&tampered).expect("json")).expect("write");
        let contract = contract(&snapshot, &["acme-git"]);
        let preparer = preparer("plain-git", dir.path(), &contract, Isolation::Sandbox);
        let error = refusal(&preparer, &contract, &dir.path().join("out"));
        assert!(
            matches!(
                error,
                ContractPreparationError::Preparer(
                    ProjectMaterializerError::SnapshotAddressMismatch { .. }
                )
            ),
            "{error}"
        );
    }

    #[test]
    fn the_plan_must_be_exactly_the_pinned_closure() {
        let snapshot = snapshot(COMMIT);
        let contract = contract(&snapshot, &["acme-git"]);
        let closure = contract.closure.as_ref().expect("closure");
        let repository = |id: &str, commit: &str| PlannedRepository {
            id: id.to_string(),
            path: id.to_string(),
            url: format!("https://git.example.invalid/{id}.git"),
            git_ref: None,
            commit: commit.to_string(),
            depends_on: Vec::new(),
            reasons: vec![ClosureReason::Selected],
            credential: None,
            track: Vec::new(),
        };
        let plan = |repositories| Plan {
            snapshot_id: snapshot.id.clone(),
            projects: vec!["vault".to_string()],
            catalog: Vec::new(),
            repositories,
            build_inputs: Vec::new(),
            required_credentials: Vec::new(),
            required_capabilities: Vec::new(),
            path_selection: None,
        };
        check_plan_matches(closure, &plan(vec![repository("secret", PIN)])).expect("the closure");
        for (case, repositories) in [
            ("moved", vec![repository("secret", COMMIT)]),
            (
                "widened",
                vec![repository("secret", PIN), repository("vault2", PIN)],
            ),
            ("narrowed", Vec::new()),
        ] {
            assert!(
                matches!(
                    check_plan_matches(closure, &plan(repositories)),
                    Err(ContractPreparationError::Diverged(_))
                ),
                "{case}"
            );
        }
    }

    #[test]
    fn local_remotes_are_the_closure_paths_with_their_alternates() {
        let dir = tempfile::tempdir().expect("dir");
        let repo = dir.path().join("secret.git");
        std::fs::create_dir_all(repo.join("objects/info")).expect("objects");
        let shared = dir.path().join("cache/objects");
        std::fs::write(
            repo.join("objects/info/alternates"),
            format!("# comment\n{}\nrelative/objects\n", shared.display()),
        )
        .expect("alternates");
        assert_eq!(
            local_path(&format!("file://{}", repo.display())),
            Some(repo.clone())
        );
        assert_eq!(local_path(&repo.display().to_string()), Some(repo.clone()));
        assert_eq!(local_path("https://git.example.invalid/x.git"), None);
        assert_eq!(local_path("relative/x.git"), None);
        assert_eq!(alternates_of(&repo), vec![shared]);
    }
}
