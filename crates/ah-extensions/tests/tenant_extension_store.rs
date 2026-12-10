// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenancy of the installed Extension store and its launch revocation list
//! (`ah_extensions::tenant_store`).
//!
//! On a multi-tenant server the store and `revocations.toml` under
//! `$AH_HOME/extensions` are what every tenant launches from, and launch does
//! not pin the installed revision. A tenant's install, update, purge or
//! revocation written there would change what every tenant runs. These tests
//! drive the real signed install transaction and the real revocation files, and
//! assert on the bytes left on disk.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use ah_extensions::grants::{RepositoryNarrowing, RuntimeSupport, TrustedGrants, TrustedScope};
use ah_extensions::install::{
    FileFragmentStore, FragmentGeneration, FragmentStore, InstallOutcome,
};
use ah_extensions::update::plan_update;
use ah_extensions::update_policy::{CheckStatus, HardCheck, ReleaseRelation};
use ah_extensions::{
    PublisherIdentity, Registry, Revocation, RevocationList, ServerExtensionStores, ServerTenancy,
    StoreCaller, StoreScope, TenantId, TenantInstallRequest, TenantStoreError, TenantWriteError,
    VerifiedArtifact, load_extension,
};
use config_core::Scope;
use support::logged;

type R<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Publish `name@version` (one skill file, no capability-bearing parts) to
/// `registry` and return the account-signed artifact an install consumes.
fn signed(registry: &Registry, work: &Path, name: &str, version: &str) -> R<VerifiedArtifact> {
    let source = work.join(format!("{name}-{version}"));
    fs::create_dir_all(&source)?;
    fs::write(
        source.join("extension.toml"),
        format!(
            "name = '{name}'\nversion = '{version}'\ndescription = 'tenant store fixture'\n\n\
             [[skills]]\npath = 'skill.md'\n"
        ),
    )?;
    fs::write(source.join("skill.md"), format!("# {name} {version}\n"))?;
    let publisher = PublisherIdentity::from_seed("tenant-fixture", [3; 32]);
    registry.publish(&load_extension(&source)?, &source, &publisher)?;
    Ok(registry.verify(name, version)?)
}

/// The authority terms every install below uses: no approvals are needed for
/// an Extension without capability-bearing parts, and every activation check
/// passed. Only *where* the install may land varies between the cases.
struct Terms {
    owner: TrustedGrants,
    admin: TrustedGrants,
    repository: RepositoryNarrowing,
    runtime: RuntimeSupport,
    checks: BTreeMap<HardCheck, CheckStatus>,
}

impl Terms {
    fn new() -> R<Self> {
        Ok(Self {
            owner: TrustedGrants::empty(TrustedScope::of(Scope::User)?),
            admin: TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?),
            repository: RepositoryNarrowing::unrestricted(),
            runtime: RuntimeSupport::none(),
            checks: HardCheck::ALL.into_iter().map(|check| (check, CheckStatus::Passed)).collect(),
        })
    }

    fn request<'a>(
        &'a self,
        artifact: &'a VerifiedArtifact,
        fragment: &'a dyn FragmentStore,
    ) -> TenantInstallRequest<'a> {
        TenantInstallRequest {
            artifact,
            fragment,
            owner: &self.owner,
            admin: &self.admin,
            repository: &self.repository,
            runtime: &self.runtime,
            checks: &self.checks,
        }
    }

    fn install(
        &self,
        stores: &ServerExtensionStores,
        caller: &StoreCaller,
        scope: StoreScope,
        artifact: &VerifiedArtifact,
        fragment: &dyn FragmentStore,
    ) -> Result<InstallOutcome, TenantWriteError> {
        stores.install(caller, scope, self.request(artifact, fragment))
    }
}

/// Every file and directory under `root`, with each file's bytes: what "nothing
/// was written" is checked against. A missing root is an empty tree.
fn tree(root: &Path) -> R<BTreeMap<String, Option<Vec<u8>>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) -> R {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let relative = path.strip_prefix(root)?.to_string_lossy().into_owned();
            if path.is_dir() {
                out.insert(relative, None);
                walk(root, &path, out)?;
            } else {
                out.insert(relative, Some(fs::read(&path)?));
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut out)?;
    }
    Ok(out)
}

/// The revocation a launch-side revocation of `name@version` adds.
fn revocation(name: &str, version: &str) -> RevocationList {
    RevocationList {
        revocations: vec![Revocation {
            name: name.to_string(),
            version: version.to_string(),
            content_hash: None,
            reason: Some("withdrawn by its publisher".to_string()),
        }],
    }
}

/// Every store write a tenant can ask for, for `scope`, each of which must be
/// refused. Returns the refusals, in a fixed order, for the caller to inspect.
fn tenant_writes(
    stores: &ServerExtensionStores,
    terms: &Terms,
    caller: &StoreCaller,
    scope: StoreScope,
    candidate: &VerifiedArtifact,
    update: &ah_extensions::update::PlannedUpdate,
    fragment: &dyn FragmentStore,
) -> Vec<(&'static str, Result<String, TenantWriteError>)> {
    vec![
        (
            "install",
            terms
                .install(stores, caller, scope, candidate, fragment)
                .map(|outcome| outcome.store_dir.display().to_string()),
        ),
        (
            "update",
            stores
                .update(caller, scope, update, terms.request(candidate, fragment))
                .map(|outcome| outcome.store_dir.display().to_string()),
        ),
        (
            "revoke",
            stores
                .revoke(
                    caller,
                    scope,
                    "notes",
                    "1.0.0",
                    None,
                    Some("compromised".into()),
                )
                .map(|list| format!("{list:?}")),
        ),
        (
            "merge-revocations",
            stores
                .merge_revocations_for_name(caller, scope, &revocation("notes", "0.9.0"), "notes")
                .map(|added| added.to_string()),
        ),
        (
            "purge",
            stores.purge(caller, scope, "notes").map(|purged| purged.to_string()),
        ),
    ]
}

/// Step (a): on a multi-tenant server whose Extension store and revocation list
/// are server-wide, every store write attributed to a tenant is refused with a
/// typed error, and nothing at all is written: not the store, not the
/// revocation list, not the tenant's grant record.
#[test]
fn tenant_store_writes_are_refused_on_a_multi_tenant_server_with_a_server_wide_store() {
    logged("tenant-writes-refused-server-wide-store", |log| {
        let temp = tempfile::tempdir()?;
        let server_root = temp.path().join("extensions");
        let registry = Registry::new(temp.path().join("market"));
        let work = temp.path().join("work");
        let terms = Terms::new()?;
        let stores = ServerExtensionStores::new(&server_root, ServerTenancy::MultiTenant);

        // The operator's server-wide install, which every tenant launches.
        let v1 = signed(&registry, &work, "notes", "1.0.0")?;
        let v2 = signed(&registry, &work, "notes", "2.0.0")?;
        let operator_record = FileFragmentStore::new(temp.path().join("operator.json"));
        let installed = terms.install(
            &stores,
            &StoreCaller::operator(),
            StoreScope::ServerWide,
            &v1,
            &operator_record,
        )?;
        writeln!(log, "operator install -> {}", installed.store_dir.display())?;
        assert_eq!(installed.store_dir, server_root.join("notes"));
        let plan = plan_update(
            &operator_record.load()?.fragment,
            "notes",
            &v2,
            &terms.owner,
            &terms.admin,
            ReleaseRelation::Upgrade,
            &terms.checks,
        )?;
        let before = tree(&server_root)?;

        let acme = TenantId::new("acme")?;
        let caller = StoreCaller::tenant_admin(acme.clone());
        let tenant_record = FileFragmentStore::new(temp.path().join("acme.json"));
        for scope in [StoreScope::OwnTenant, StoreScope::ServerWide] {
            for (write, result) in
                tenant_writes(&stores, &terms, &caller, scope, &v2, &plan, &tenant_record)
            {
                writeln!(log, "{scope:?} {write} -> {result:?}")?;
                let error = result.expect_err("a tenant write on a server-wide store is refused");
                let refusal = error.refusal().unwrap_or_else(|| {
                    panic!("{scope:?} {write}: refused by the tenancy rules, not by {error}")
                });
                if scope == StoreScope::OwnTenant {
                    assert_eq!(
                        refusal,
                        &TenantStoreError::PerTenantStoreRequired {
                            tenant: acme.clone()
                        },
                        "{write}"
                    );
                    assert!(
                        error.to_string().contains("server-wide"),
                        "the refusal says why: {error}"
                    );
                }
            }
        }

        assert_eq!(
            tree(&server_root)?,
            before,
            "a refused tenant write leaves the server-wide store and revocation list untouched"
        );
        assert!(
            !temp.path().join("acme.json").exists(),
            "a refused install commits no grant record"
        );
        assert_eq!(
            tenant_record.load()?.generation,
            FragmentGeneration::INITIAL
        );
        Ok(())
    });
}

/// The control for the refusal above: on a single-tenant server the very same
/// caller's writes land in the one server-wide store, so the refusal is the
/// tenancy rule and not a broken fixture.
#[test]
fn single_tenant_store_writes_land_in_the_server_wide_store() {
    logged("single-tenant-writes-server-wide", |log| {
        let temp = tempfile::tempdir()?;
        let server_root = temp.path().join("extensions");
        let registry = Registry::new(temp.path().join("market"));
        let terms = Terms::new()?;
        let stores = ServerExtensionStores::new(&server_root, ServerTenancy::SingleTenant);
        let caller = StoreCaller::tenant_admin(TenantId::new("acme")?);
        let v1 = signed(&registry, &temp.path().join("work"), "notes", "1.0.0")?;
        let record = FileFragmentStore::new(temp.path().join("acme.json"));

        let outcome = terms.install(&stores, &caller, StoreScope::OwnTenant, &v1, &record)?;
        writeln!(log, "install -> {}", outcome.store_dir.display())?;
        assert_eq!(outcome.store_dir, server_root.join("notes"));
        stores.revoke(&caller, StoreScope::OwnTenant, "notes", "0.9.0", None, None)?;
        let list = RevocationList::load_from_root(&server_root)?;
        assert_eq!(list.revocations.len(), 1, "{list:?}");
        assert!(stores.purge(&caller, StoreScope::OwnTenant, "notes")?);
        assert!(!server_root.join("notes").exists());
        Ok(())
    });
}
