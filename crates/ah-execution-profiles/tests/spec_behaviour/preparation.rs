// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Preparing an admitted contract's workspace (`preparation.rs`): what a
//! confined fetch must be able to read.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_execution_profiles::admission::{SealInputs, seal};
use ah_execution_profiles::preparation::{
    ContractPreparationError, contract_preparer_options, local_remote_paths, local_remotes,
};
use ah_execution_profiles::{LaunchSettings, resolve_contract};
use ah_project_materializer::protocol::PROTOCOL_VERSION;
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    CredentialSource, EffectObserver, Isolation, PreparerDirs, PreparerOptions,
    ProjectMaterializerClient, ProjectMaterializerPreparer, RepositoryCredential,
};
use ah_rest_api_contract::execution_profiles::{ContractClosure, ExecutionContract};

/// A credential source holding nothing.
#[derive(Debug)]
struct NoCredentials;

impl CredentialSource for NoCredentials {
    fn credential(&self, _reference: &str) -> Option<RepositoryCredential> {
        None
    }
}

/// Write `lines` as the alternates file at `file`.
fn alternates(file: &Path, lines: &str) {
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("objects/info");
    std::fs::write(file, lines).expect("alternates");
}

/// The local remotes among a closure's URLs are the local paths and `file://`
/// URLs, each with the absolute object directories its alternates name (bare
/// or not), sorted and without repeats. A network URL or a relative path names
/// no local remote, and an alternates file's blank lines, comments and
/// relative entries name nothing.
///
/// Kills `preparation.rs` `local_remote_paths` → `vec![Default::default()]`,
/// `local_path` → `Some(Default::default())`, `alternates_of` →
/// `vec![Default::default()]` and deletion of `!` in `alternates_of`.
#[test]
fn test_preparation_local_remotes_include_their_alternates() {
    let root = tempfile::tempdir().expect("a directory");
    let bare = root.path().join("bare.git");
    alternates(
        &bare.join("objects/info/alternates"),
        "# borrowed objects\n\n/srv/objects-a\nrelative/objects\n",
    );
    let worktree = root.path().join("work");
    alternates(
        &worktree.join(".git/objects/info/alternates"),
        "  /srv/objects-b  \n",
    );
    let bare_url = format!("file://{}", bare.display());
    let worktree_path = worktree.display().to_string();
    let urls = [
        bare_url.as_str(),
        worktree_path.as_str(),
        "https://forge.example/app.git",
        "relative/checkout",
        bare_url.as_str(),
    ];
    let expected: BTreeSet<PathBuf> = [
        bare.clone(),
        worktree.clone(),
        PathBuf::from("/srv/objects-a"),
        PathBuf::from("/srv/objects-b"),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        local_remote_paths(urls),
        expected.into_iter().collect::<Vec<_>>()
    );
    // Negative control: no local remote, nothing to read.
    assert!(local_remote_paths(["https://forge.example/app.git"]).is_empty());
}

/// The policy a server prepares an admitted contract's workspace with
/// confines both operation classes and carries what the caller hands it: the
/// local remotes it trusts, as the confined fetch's readable paths, and the
/// observer that receives every side effect.
///
/// Kills `preparation.rs` deletion of the `readable_paths` and `observer`
/// fields from the `PreparerOptions` expression in
/// `contract_preparer_options`.
#[test]
fn test_preparation_policy_carries_the_trusted_remotes_and_the_observer() {
    let contract = empty_contract();
    let trusted = vec![PathBuf::from("/srv/git/app.git")];
    let options = contract_preparer_options(
        &contract,
        Arc::new(NoCredentials),
        trusted.clone(),
        Some(EffectObserver::new(|_| {})),
    );
    assert_eq!(options.readable_paths, trusted);
    assert!(options.observer.is_some(), "the observer is the caller's");
    assert_eq!(options.isolation, Isolation::Sandbox);
    assert_eq!(options.fetch_isolation, Isolation::Sandbox);
    assert!(!options.fall_back_to_unconfined);
    assert!(options.credentials.is_some());
    // Negative control: no observer handed in, none set.
    let options = contract_preparer_options(&contract, Arc::new(NoCredentials), Vec::new(), None);
    assert!(options.observer.is_none());
    assert!(options.readable_paths.is_empty());
}

/// A preparer of the built-in plain Git materializer over `state`. Its argv
/// is this test binary, which is never run: each case is decided before the
/// materializer is invoked.
fn preparer(state: &Path) -> ProjectMaterializerPreparer {
    let descriptor = ProjectMaterializerDescriptor {
        id: "plain-git".to_string(),
        argv: vec![std::env::current_exe().expect("test binary").display().to_string()],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: Vec::new(),
        origin: DescriptorOrigin::Builtin,
    };
    ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(descriptor).expect("client"),
        PreparerDirs {
            cache_dir: state.join("cache"),
            state_dir: state.join("state"),
        },
        PreparerOptions::default(),
    )
}

/// An admitted contract with nothing in it.
fn empty_contract() -> ExecutionContract {
    seal(
        &resolve_contract(&LaunchSettings::default()),
        &SealInputs {
            policy_revision: "sha256:policy".into(),
            ..SealInputs::default()
        },
    )
    .expect("an empty contract seals")
    .contract
}

/// The local remotes of a contract are those of the closure it pinned,
/// planned from the snapshot it was planned from: a contract that pins no
/// closure, or whose snapshot is not recorded here, has none to give, and is
/// refused rather than answered with a path.
///
/// Kills `preparation.rs` `local_remotes` → `Ok(vec![Default::default()])`.
#[tokio::test]
async fn test_preparation_local_remotes_need_the_pinned_closure() {
    let state = tempfile::tempdir().expect("a state directory");
    let preparer = preparer(state.path());
    let mut contract = empty_contract();
    assert!(
        matches!(
            local_remotes(&preparer, &contract).await,
            Err(ContractPreparationError::NoClosure)
        ),
        "a contract without a closure"
    );
    contract.closure = Some(ContractClosure {
        materializer: "plain-git".to_string(),
        snapshot_id: format!("sha256:{}", "ab".repeat(32)),
        source_commit: "1".repeat(40),
        projects: vec!["app".to_string()],
        repositories: Vec::new(),
    });
    let unrecorded = local_remotes(&preparer, &contract).await;
    assert!(
        matches!(unrecorded, Err(ContractPreparationError::NoSnapshot(..))),
        "{unrecorded:?}"
    );
}
