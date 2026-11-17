// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side preparation of a session's workspace under its admitted
//! execution contract (milestone WA3; `specs/Workspace-Repositories.md` §
//! "Full workspace starting points and session views", "Server-side
//! preparation").
//!
//! At dispatch, after the contract's grants are re-checked
//! (`crate::admission::reauthorize`) and before the working copy is
//! provisioned, a session whose contract pins a dependency closure gets that
//! closure materialized through the confined project-materializer preparer
//! ([`ah_execution_profiles::preparation`]):
//!
//! - nothing is resolved again: the snapshot the contract recorded is
//!   materialized, and `materialize` runs in the session sandbox, fetching
//!   only the closure's repositories; a server never fetches unconfined;
//! - the only credentials released are the contract's
//!   `materialization_credentials`, read from this organization's credential
//!   store (`<project-materializer-dir>/credentials/<org-id>/`,
//!   [`DirectoryCredentialSource`]), each scoped to the closure repositories
//!   that name it;
//! - a single-tenant server lets the confined fetch read the closure's local
//!   remotes (`file://` and absolute paths, with their alternates); a
//!   multi-tenant server never does;
//! - the workspace is materialized at
//!   `<project-materializer-dir>/sessions/<org-id>/<session-id>/`, which
//!   becomes the session's workspace: the working-copy mode applies to it.
//!   The executor reclaims it ([`ContractWorkspacePreparer::reclaim`]) when it
//!   releases the session's workspace and no other session still works in it.
//!
//! The executor uses only the built-in plain Git materializer, the one
//! admission plans closures with (`ServerPlanner`); a closure planned by any
//! other materializer is refused.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_execution_profiles::Tenancy;
use ah_execution_profiles::preparation::{
    PreparedContractWorkspace, contract_preparer_options, local_remotes, prepare_contract_workspace,
};
use ah_project_materializer::registry::ProjectMaterializerDescriptor;
use ah_project_materializer::{
    CredentialSource, DirectoryCredentialSource, EffectObserver, PreparerDirs, PreparerEffect,
    PreparerOptions, ProjectMaterializerClient, ProjectMaterializerPreparer,
};
use ah_rest_api_contract::execution_profiles::ExecutionContract;

use crate::side_effects::{SideEffect, SideEffectCounters};

/// Prepares sessions' workspaces from their admitted contracts.
#[derive(Debug, Clone)]
pub struct ContractWorkspacePreparer {
    base: PathBuf,
    descriptor: ProjectMaterializerDescriptor,
    tenancy: Tenancy,
    side_effects: Arc<SideEffectCounters>,
}

impl ContractWorkspacePreparer {
    /// A preparer over `base` (the server's project materializer directory,
    /// whose `state/` holds the snapshots admission planned from) running
    /// `descriptor`.
    pub fn new(
        base: PathBuf,
        descriptor: ProjectMaterializerDescriptor,
        tenancy: Tenancy,
        side_effects: Arc<SideEffectCounters>,
    ) -> Self {
        Self {
            base,
            descriptor,
            tenancy,
            side_effects,
        }
    }

    /// The preparer of a server configured by `config`, or `None` when it
    /// has no project materializer directory or cannot find its `ah`
    /// executable — the cases in which admission plans no closure either.
    pub fn from_config(
        config: &crate::config::ServerConfig,
        side_effects: Arc<SideEffectCounters>,
    ) -> Option<Self> {
        let base = crate::handlers::execution_profiles::preparer_base_of(config)?;
        let descriptor = crate::handlers::execution_profiles::builtin_plain_git()?;
        Some(Self::new(
            base,
            descriptor,
            crate::handlers::execution_profiles::tenancy_of(config),
            side_effects,
        ))
    }

    /// The directory holding `org_id`'s repository credentials.
    pub fn credentials_dir(&self, org_id: &str) -> Result<PathBuf, String> {
        Ok(self.base.join("credentials").join(path_component("organization", org_id)?))
    }

    /// Where `session_id`'s workspace is materialized.
    pub fn destination(&self, org_id: &str, session_id: &str) -> Result<PathBuf, String> {
        Ok(self
            .base
            .join("sessions")
            .join(path_component("organization", org_id)?)
            .join(path_component("session", session_id)?))
    }

    /// The session whose prepared directory holds `path` (its own workspace,
    /// or one a continuation inherited), if `path` lies in one of `org_id`'s.
    /// Lexical: `path` is a workspace path this preparer produced.
    pub fn owner_of(&self, org_id: &str, path: &Path) -> Option<String> {
        let sessions =
            self.base.join("sessions").join(path_component("organization", org_id).ok()?);
        let relative = path.strip_prefix(&sessions).ok()?;
        let owner = relative.components().next()?.as_os_str().to_str()?;
        path_component("session", owner).ok().map(str::to_string)
    }

    /// Remove `session_id`'s prepared directory
    /// (`<base>/sessions/<org>/<session>/`), the exact path
    /// [`Self::destination`] names, and nothing else: never the cache, the
    /// state (snapshot and invocation records) or the credential store. A
    /// prepared clone is self-contained (no alternates), so no shared object
    /// store is reached. `Ok(false)`: there is none. A path that is not a real
    /// directory (a symbolic link, a file) is refused and left in place, never
    /// followed. The caller decides that no active session works in it.
    pub fn reclaim(&self, org_id: &str, session_id: &str) -> Result<bool, String> {
        let dir = self.destination(org_id, session_id)?;
        match std::fs::symlink_metadata(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(format!("cannot inspect {}: {error}", dir.display())),
            Ok(meta) if !meta.file_type().is_dir() => Err(format!(
                "{} is not a directory the preparer made; it is left in place",
                dir.display()
            )),
            Ok(_) => std::fs::remove_dir_all(&dir)
                .map(|()| true)
                .map_err(|error| format!("cannot remove {}: {error}", dir.display())),
        }
    }

    /// Materialize `contract`'s closure for `session_id` of
    /// `org_id` (see the module docs). The error names what failed and, when
    /// the credential broker refused requests, how many.
    pub async fn prepare(
        &self,
        org_id: &str,
        session_id: &str,
        contract: &ExecutionContract,
    ) -> Result<PreparedContractWorkspace, String> {
        let destination = self.destination(org_id, session_id)?;
        let credentials: Arc<dyn CredentialSource> = Arc::new(DirectoryCredentialSource::new(
            self.credentials_dir(org_id)?,
        ));
        let dirs = PreparerDirs {
            cache_dir: self.base.join("cache"),
            state_dir: self.base.join("state"),
        };
        let readable = match self.tenancy {
            Tenancy::SingleTenant => {
                // Planning is pure: a preparer without readable paths plans.
                let planner = self.preparer(dirs.clone(), PreparerOptions::default())?;
                local_remotes(&planner, contract).await.map_err(|error| error.to_string())?
            }
            Tenancy::MultiTenant => Vec::new(),
        };
        let refused = Arc::new(AtomicUsize::new(0));
        let observer = {
            let refused = Arc::clone(&refused);
            let counters = Arc::clone(&self.side_effects);
            EffectObserver::new(move |effect| match effect {
                PreparerEffect::Resolve | PreparerEffect::Materialize => {
                    counters.record(SideEffect::Clone)
                }
                PreparerEffect::CredentialsRefused(count) => {
                    refused.fetch_add(count, Ordering::SeqCst);
                }
            })
        };
        let options = contract_preparer_options(contract, credentials, readable, Some(observer));
        let preparer = self.preparer(dirs, options)?;
        let outcome = prepare_contract_workspace(&preparer, contract, &destination).await;
        let refused = refused.load(Ordering::SeqCst);
        outcome.map_err(|error| {
            if refused > 0 {
                format!(
                    "{error}; the credential broker refused {refused} credential request(s) for \
                     repositories whose reference the contract does not release"
                )
            } else {
                error.to_string()
            }
        })
    }

    fn preparer(
        &self,
        dirs: PreparerDirs,
        options: PreparerOptions,
    ) -> Result<ProjectMaterializerPreparer, String> {
        let client = ProjectMaterializerClient::new(self.descriptor.clone())
            .map_err(|error| format!("cannot run materializer {}: {error}", self.descriptor.id))?;
        Ok(ProjectMaterializerPreparer::new(client, dirs, options))
    }
}

/// `value` as one path component: non-empty, no separator, not `.`/`..`.
fn path_component<'a>(what: &str, value: &'a str) -> Result<&'a str, String> {
    let plain = !value.is_empty()
        && value != "."
        && value != ".."
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if plain {
        Ok(value)
    } else {
        Err(format!(
            "the {what} identity {value:?} cannot name a directory"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_cannot_leave_the_preparer_directory() {
        let preparer = ContractWorkspacePreparer::new(
            PathBuf::from("/srv/materializers"),
            ProjectMaterializerDescriptor {
                id: "plain-git".to_string(),
                argv: vec!["/bin/false".to_string()],
                protocol_version: ah_project_materializer::protocol::PROTOCOL_VERSION,
                config: None,
                required_capabilities: Vec::new(),
                origin: ah_project_materializer::registry::DescriptorOrigin::Builtin,
            },
            Tenancy::SingleTenant,
            Arc::new(SideEffectCounters::default()),
        );
        for bad in ["", ".", "..", "a/b", "../x", "a\\b"] {
            assert!(preparer.destination("org", bad).is_err(), "{bad:?}");
            assert!(preparer.credentials_dir(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            preparer.destination("00000000-0000-0000-0000-000000000000", "01HX").unwrap(),
            PathBuf::from("/srv/materializers/sessions/00000000-0000-0000-0000-000000000000/01HX")
        );
        assert_eq!(
            preparer.credentials_dir("acme").unwrap(),
            PathBuf::from("/srv/materializers/credentials/acme")
        );
        assert_eq!(
            preparer.owner_of(
                "acme",
                Path::new("/srv/materializers/sessions/acme/s1/secret")
            ),
            Some("s1".to_string())
        );
        assert_eq!(
            preparer.owner_of("acme", Path::new("/srv/materializers/sessions/acme/s1")),
            Some("s1".to_string())
        );
        for outside in [
            "/srv/materializers/sessions/other/s1",
            "/srv/materializers/cache/s1",
            "/srv/materializers/sessions/acme",
            "/elsewhere/launch",
        ] {
            assert_eq!(
                preparer.owner_of("acme", Path::new(outside)),
                None,
                "{outside}"
            );
        }
    }

    /// Real filesystem: `reclaim` removes exactly the session's prepared
    /// directory, keeps its siblings and the preparer's cache, state and
    /// credential store, and never follows a symbolic link.
    #[test]
    fn reclaim_removes_only_the_sessions_prepared_directory() {
        let base = tempfile::tempdir().expect("base");
        let preparer = ContractWorkspacePreparer::new(
            base.path().to_path_buf(),
            ProjectMaterializerDescriptor {
                id: "plain-git".to_string(),
                argv: vec!["/bin/false".to_string()],
                protocol_version: ah_project_materializer::protocol::PROTOCOL_VERSION,
                config: None,
                required_capabilities: Vec::new(),
                origin: ah_project_materializer::registry::DescriptorOrigin::Builtin,
            },
            Tenancy::SingleTenant,
            Arc::new(SideEffectCounters::default()),
        );
        let mine = preparer.destination("acme", "s1").unwrap();
        let sibling = preparer.destination("acme", "s2").unwrap();
        for dir in [&mine, &sibling] {
            std::fs::create_dir_all(dir.join("secret/.git")).expect("clone");
            std::fs::write(dir.join("secret/file"), "x").expect("file");
        }
        let kept = [
            "cache/plain-git/x",
            "state/snapshots/x",
            "credentials/acme/acme-git.json",
        ];
        for file in kept {
            let path = base.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).expect("parent");
            std::fs::write(&path, "kept").expect("kept");
        }
        assert_eq!(preparer.reclaim("acme", "s1"), Ok(true));
        assert!(!mine.exists());
        assert!(
            sibling.join("secret/file").is_file(),
            "another session's directory is kept"
        );
        for file in kept {
            assert!(base.path().join(file).is_file(), "{file} is kept");
        }
        assert_eq!(preparer.reclaim("acme", "s1"), Ok(false), "idempotent");

        // A symbolic link in the session's place is refused, its target kept.
        #[cfg(unix)]
        {
            let target = base.path().join("elsewhere");
            std::fs::create_dir_all(&target).expect("target");
            std::fs::write(target.join("precious"), "x").expect("precious");
            std::os::unix::fs::symlink(&target, preparer.destination("acme", "s3").unwrap())
                .expect("link");
            assert!(preparer.reclaim("acme", "s3").is_err());
            assert!(target.join("precious").is_file());
        }
    }
}
