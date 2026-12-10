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
use ah_extensions::tenant_store::TENANTS_DIR;
use ah_extensions::update::plan_update;
use ah_extensions::update_policy::{CheckStatus, HardCheck, ReleaseRelation};
use ah_extensions::{
    ExtensionStore, PerTenantStore, PublisherIdentity, Registry, Revocation, RevocationList,
    ServerExtensionStores, ServerTenancy, StoreCaller, StoreScope, TenantId, TenantInstallRequest,
    TenantStoreError, TenantWriteError, VerifiedArtifact, VersionIdentity, load_extension,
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

/// A multi-tenant server over `server_root` that keeps a store per tenant.
fn per_tenant_server(server_root: &Path) -> ServerExtensionStores {
    ServerExtensionStores::new(server_root, ServerTenancy::MultiTenant)
        .with_per_tenant_store(PerTenantStore::Enabled)
}

/// The version of `name` a launch for `tenant` resolves, read from the manifest
/// in the directory the launch store resolves the name to.
fn launched(
    stores: &ServerExtensionStores,
    tenant: Option<&TenantId>,
    name: &str,
) -> R<Option<String>> {
    match stores.launch_store(tenant).extension_dir(name) {
        Some(dir) => Ok(Some(load_extension(&dir)?.manifest.version)),
        None => Ok(None),
    }
}

/// Every build of `name@version`, as a revocation without a content hash
/// matches it.
fn any_build(name: &str, version: &str) -> VersionIdentity {
    VersionIdentity {
        name: name.to_string(),
        version: version.to_string(),
        content_hash: "any-build".to_string(),
    }
}

/// Check 1: with the per-tenant store, one tenant's install, revocation,
/// revocation propagation and purge are invisible to another tenant (and to
/// the operator's server-wide view), and no reference another tenant can write
/// reaches the first tenant's store.
#[test]
fn tenant_installs_and_revocations_are_invisible_to_other_tenants() {
    logged("tenant-isolation", |log| {
        let temp = tempfile::tempdir()?;
        let server_root = temp.path().join("extensions");
        let registry = Registry::new(temp.path().join("market"));
        let work = temp.path().join("work");
        let terms = Terms::new()?;
        let stores = per_tenant_server(&server_root);
        let (acme, globex) = (TenantId::new("acme")?, TenantId::new("globex")?);
        let acme_admin = StoreCaller::tenant_admin(acme.clone());
        let globex_admin = StoreCaller::tenant_admin(globex.clone());
        let v1 = signed(&registry, &work, "notes", "1.0.0")?;
        let v2 = signed(&registry, &work, "notes", "2.0.0")?;

        // acme installs notes@1.0.0, revokes notes@2.0.0, and propagates a
        // registry revocation of notes@0.9.0, all in its own store.
        let acme_record = FileFragmentStore::new(temp.path().join("acme.json"));
        let outcome = terms.install(
            &stores,
            &acme_admin,
            StoreScope::OwnTenant,
            &v1,
            &acme_record,
        )?;
        writeln!(log, "acme install -> {}", outcome.store_dir.display())?;
        assert_eq!(outcome.store_dir, stores.tenant_root(&acme).join("notes"));
        stores.revoke(
            &acme_admin,
            StoreScope::OwnTenant,
            "notes",
            "2.0.0",
            None,
            Some("acme withdrew it".into()),
        )?;
        let added = stores.merge_revocations_for_name(
            &acme_admin,
            StoreScope::OwnTenant,
            &revocation("notes", "0.9.0"),
            "notes",
        )?;
        assert_eq!(added, 1);

        // acme launches what it installed and honours its own revocations...
        assert_eq!(
            launched(&stores, Some(&acme), "notes")?.as_deref(),
            Some("1.0.0")
        );
        let acme_revocations = stores.launch_revocations(Some(&acme))?;
        assert!(acme_revocations.is_revoked(v2.identity()));
        assert!(acme_revocations.is_revoked(&any_build("notes", "0.9.0")));

        // ...and globex sees none of it, nor does the operator's view.
        assert_eq!(launched(&stores, Some(&globex), "notes")?, None);
        assert!(stores.launch_store(Some(&globex)).extension_names().is_empty());
        assert!(stores.launch_revocations(Some(&globex))?.revocations.is_empty());
        assert_eq!(launched(&stores, None, "notes")?, None);
        assert!(stores.launch_revocations(None)?.revocations.is_empty());

        // globex installs the very version acme revoked: globex launches it,
        // unrevoked, while acme keeps 1.0.0 and keeps refusing 2.0.0.
        let globex_record = FileFragmentStore::new(temp.path().join("globex.json"));
        terms.install(
            &stores,
            &globex_admin,
            StoreScope::OwnTenant,
            &v2,
            &globex_record,
        )?;
        assert_eq!(
            launched(&stores, Some(&globex), "notes")?.as_deref(),
            Some("2.0.0")
        );
        assert!(!stores.launch_revocations(Some(&globex))?.is_revoked(v2.identity()));
        assert_eq!(
            launched(&stores, Some(&acme), "notes")?.as_deref(),
            Some("1.0.0")
        );
        assert!(stores.launch_revocations(Some(&acme))?.is_revoked(v2.identity()));

        // globex purges its copy; acme's copy stays.
        assert!(stores.purge(&globex_admin, StoreScope::OwnTenant, "notes")?);
        assert_eq!(launched(&stores, Some(&globex), "notes")?, None);
        assert_eq!(
            launched(&stores, Some(&acme), "notes")?.as_deref(),
            Some("1.0.0")
        );

        // No reference globex can write resolves into acme's store.
        let globex_store = stores.launch_store(Some(&globex));
        for crafted in [
            "../acme/notes",
            ".tenants/acme/notes",
            "../../extensions/.tenants/acme/notes",
        ] {
            assert_eq!(globex_store.extension_dir(crafted), None, "{crafted}");
        }
        // Nothing reached the server-wide store.
        assert!(!server_root.join("notes").exists());
        assert!(!server_root.join("revocations.toml").exists());
        Ok(())
    });
}

/// Check 2: the server operator's server-wide entries, an install and a
/// revocation, apply to every tenant, and a tenant's own store can shadow the
/// operator's Extension for that tenant alone but cannot lift the operator's
/// revocation.
#[test]
fn an_operator_server_wide_entry_applies_to_every_tenant() {
    logged("tenant-operator-entries", |log| {
        let temp = tempfile::tempdir()?;
        let server_root = temp.path().join("extensions");
        let registry = Registry::new(temp.path().join("market"));
        let work = temp.path().join("work");
        let terms = Terms::new()?;
        let stores = per_tenant_server(&server_root);
        let (acme, globex) = (TenantId::new("acme")?, TenantId::new("globex")?);
        let v1 = signed(&registry, &work, "ops-tool", "1.0.0")?;
        let v2 = signed(&registry, &work, "ops-tool", "2.0.0")?;

        let operator = StoreCaller::operator();
        let operator_record = FileFragmentStore::new(temp.path().join("operator.json"));
        let outcome = terms.install(
            &stores,
            &operator,
            StoreScope::ServerWide,
            &v2,
            &operator_record,
        )?;
        writeln!(log, "operator install -> {}", outcome.store_dir.display())?;
        assert_eq!(outcome.store_dir, server_root.join("ops-tool"));
        stores.revoke(
            &operator,
            StoreScope::ServerWide,
            "ops-tool",
            "1.0.0",
            None,
            Some("compromised".into()),
        )?;

        for tenant in [Some(&acme), Some(&globex), None] {
            assert_eq!(
                launched(&stores, tenant, "ops-tool")?.as_deref(),
                Some("2.0.0"),
                "{tenant:?} launches the operator's install"
            );
            assert!(
                stores.launch_revocations(tenant)?.is_revoked(v1.identity()),
                "{tenant:?} honours the operator's revocation"
            );
        }

        // acme installs the revoked 1.0.0 in its own store: it shadows the
        // operator's 2.0.0 for acme alone, and the operator's revocation still
        // refuses it at acme's launch.
        let acme_admin = StoreCaller::tenant_admin(acme.clone());
        let acme_record = FileFragmentStore::new(temp.path().join("acme.json"));
        terms.install(
            &stores,
            &acme_admin,
            StoreScope::OwnTenant,
            &v1,
            &acme_record,
        )?;
        assert_eq!(
            launched(&stores, Some(&acme), "ops-tool")?.as_deref(),
            Some("1.0.0")
        );
        assert!(stores.launch_revocations(Some(&acme))?.is_revoked(v1.identity()));
        assert_eq!(
            launched(&stores, Some(&globex), "ops-tool")?.as_deref(),
            Some("2.0.0")
        );
        Ok(())
    });
}

/// Check 3: a tenant administrator, or any caller who is not the server
/// operator, cannot write a server-wide entry: not an install, an update, a
/// revocation, a revocation propagation or a purge. The refused writes leave
/// every byte under the store root as it was, and the operator's entries keep
/// applying to the tenant.
#[test]
fn a_tenant_admin_cannot_write_a_server_wide_entry() {
    logged("tenant-admin-server-wide-refused", |log| {
        let temp = tempfile::tempdir()?;
        let server_root = temp.path().join("extensions");
        let registry = Registry::new(temp.path().join("market"));
        let work = temp.path().join("work");
        let terms = Terms::new()?;
        let stores = per_tenant_server(&server_root);
        let acme = TenantId::new("acme")?;
        let v1 = signed(&registry, &work, "notes", "1.0.0")?;
        let v2 = signed(&registry, &work, "notes", "2.0.0")?;

        let operator_record = FileFragmentStore::new(temp.path().join("operator.json"));
        terms.install(
            &stores,
            &StoreCaller::operator(),
            StoreScope::ServerWide,
            &v1,
            &operator_record,
        )?;
        stores.revoke(
            &StoreCaller::operator(),
            StoreScope::ServerWide,
            "notes",
            "0.1.0",
            None,
            None,
        )?;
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

        let record = FileFragmentStore::new(temp.path().join("acme.json"));
        for caller in [
            StoreCaller::tenant_admin(acme.clone()),
            StoreCaller::new(None, false),
        ] {
            for (write, result) in tenant_writes(
                &stores,
                &terms,
                &caller,
                StoreScope::ServerWide,
                &v2,
                &plan,
                &record,
            ) {
                writeln!(log, "{caller:?} {write} -> {result:?}")?;
                let error = result.expect_err("only the operator writes server-wide");
                assert_eq!(
                    error.refusal(),
                    Some(&TenantStoreError::ServerWideRequiresOperator {
                        tenant: caller.tenant().cloned()
                    }),
                    "{write}: {error}"
                );
            }
        }
        assert_eq!(tree(&server_root)?, before, "no server-wide byte changed");
        assert_eq!(
            launched(&stores, Some(&acme), "notes")?.as_deref(),
            Some("1.0.0")
        );
        assert!(stores.launch_revocations(Some(&acme))?.is_revoked(&any_build("notes", "0.1.0")));
        Ok(())
    });
}

/// Check 4: step (a)'s refusal holds while the per-tenant store is disabled,
/// or not configured at all. Every tenant write is refused, nothing is written,
/// no tenant store is even created, and a launch for the tenant reads only the
/// server-wide store.
#[test]
fn the_tenant_write_refusal_holds_while_the_per_tenant_store_is_disabled_or_absent() {
    logged("tenant-refusal-per-tenant-store-off", |log| {
        let temp = tempfile::tempdir()?;
        let registry = Registry::new(temp.path().join("market"));
        let work = temp.path().join("work");
        let terms = Terms::new()?;
        let acme = TenantId::new("acme")?;
        let v1 = signed(&registry, &work, "notes", "1.0.0")?;
        let v2 = signed(&registry, &work, "notes", "2.0.0")?;

        for (label, configure) in [
            ("absent", None),
            ("disabled", Some(PerTenantStore::Disabled)),
        ] {
            let server_root = temp.path().join(label).join("extensions");
            let mut stores = ServerExtensionStores::new(&server_root, ServerTenancy::MultiTenant);
            if let Some(per_tenant) = configure {
                stores = stores.with_per_tenant_store(per_tenant);
            }
            assert_eq!(
                stores.per_tenant_store(),
                PerTenantStore::Disabled,
                "{label}"
            );
            let operator_record = FileFragmentStore::new(temp.path().join(label).join("op.json"));
            terms.install(
                &stores,
                &StoreCaller::operator(),
                StoreScope::ServerWide,
                &v1,
                &operator_record,
            )?;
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

            let caller = StoreCaller::tenant_admin(acme.clone());
            let record = FileFragmentStore::new(temp.path().join(label).join("acme.json"));
            for (write, result) in tenant_writes(
                &stores,
                &terms,
                &caller,
                StoreScope::OwnTenant,
                &v2,
                &plan,
                &record,
            ) {
                writeln!(log, "{label} {write} -> {result:?}")?;
                let error = result.expect_err("no per-tenant store: the write is refused");
                assert_eq!(
                    error.refusal(),
                    Some(&TenantStoreError::PerTenantStoreRequired {
                        tenant: acme.clone()
                    }),
                    "{label} {write}: {error}"
                );
            }
            assert_eq!(tree(&server_root)?, before, "{label}: nothing written");
            assert!(
                !server_root.join(TENANTS_DIR).exists(),
                "{label}: no tenant store is created"
            );
            assert_eq!(
                stores.launch_roots(Some(&acme)),
                std::slice::from_ref(&server_root),
                "{label}: a launch reads the server-wide store alone"
            );
        }
        Ok(())
    });
}
