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

use ah_extensions::fragment::effective_enabled_set;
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

/// Publish `name@version` with one skill and one UI plugin whose
/// `ah-plugin.json` id is `plugin_id`, its script marked with `name@version`,
/// and return the signed artifact. Two tenants' trees of one name and one
/// plugin id then differ only in what they carry.
fn signed_with_ui_plugin(
    registry: &Registry,
    work: &Path,
    name: &str,
    version: &str,
    plugin_id: &str,
) -> R<VerifiedArtifact> {
    let source = work.join(format!("{name}-{version}"));
    fs::create_dir_all(source.join("ui"))?;
    fs::write(
        source.join("extension.toml"),
        format!(
            "name = '{name}'\nversion = '{version}'\ndescription = 'tenant store fixture'\n\n\
             [[skills]]\npath = 'skill.md'\n\n[[ui_plugins]]\npath = 'ui'\n"
        ),
    )?;
    fs::write(source.join("skill.md"), format!("# {name} {version}\n"))?;
    fs::write(
        source.join("ui/ah-plugin.json"),
        format!("{{\"id\": \"{plugin_id}\", \"name\": \"{name} {version}\"}}\n"),
    )?;
    fs::write(
        source.join("ui/index.js"),
        format!("export const build = '{name}@{version}';\n"),
    )?;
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

/// The enabled set `fragment` gives its tenant (`extensions.<name>.enabled`
/// minus the admin-disabled ones), read back from the stored fragment.
fn enabled_set(fragment: &FileFragmentStore) -> R<Vec<String>> {
    let document = fragment.load()?.fragment.document;
    Ok(effective_enabled_set(&document).into_iter().collect())
}

/// Check 5 (enablement): a tenant's enablement lands in that tenant's own
/// `extensions` fragment and resolves the name the way its launches do, its own
/// store first and then the server-wide store. Two tenants hold different trees
/// named `notes` (and the operator a third); one tenant's enablement leaves the
/// other's fragment byte for byte as it was, and a tenant cannot enable an
/// Extension only another tenant installed.
#[test]
fn a_tenant_enablement_stays_in_its_own_fragment_and_resolves_its_own_tree() {
    logged("tenant-enablement", |log| {
        let temp = tempfile::tempdir()?;
        let server_root = temp.path().join("extensions");
        let registry = Registry::new(temp.path().join("market"));
        let work = temp.path().join("work");
        let terms = Terms::new()?;
        let stores = per_tenant_server(&server_root);
        let (acme, globex, initech) = (
            TenantId::new("acme")?,
            TenantId::new("globex")?,
            TenantId::new("initech")?,
        );
        let (acme_admin, globex_admin, initech_admin) = (
            StoreCaller::tenant_admin(acme.clone()),
            StoreCaller::tenant_admin(globex.clone()),
            StoreCaller::tenant_admin(initech.clone()),
        );
        // acme's `notes` carries only a skill; globex's and the operator's also
        // carry a UI plugin, which makes them privileged.
        let acme_notes = signed(&registry, &work, "notes", "1.0.0")?;
        let globex_notes = signed_with_ui_plugin(&registry, &work, "notes", "2.0.0", "notes-ui")?;
        let operator_notes = signed_with_ui_plugin(&registry, &work, "notes", "3.0.0", "notes-ui")?;
        let acme_only = signed(&registry, &work, "acme-only", "1.0.0")?;

        // The operator's server-wide `notes`, and each tenant's own `notes`
        // (globex's enabled in its own fragment).
        let operator_record = FileFragmentStore::new(temp.path().join("operator.json"));
        terms.install(
            &stores,
            &StoreCaller::operator(),
            StoreScope::ServerWide,
            &operator_notes,
            &operator_record,
        )?;
        let acme_record = FileFragmentStore::new(temp.path().join("acme.json"));
        let globex_record = FileFragmentStore::new(temp.path().join("globex.json"));
        let initech_record = FileFragmentStore::new(temp.path().join("initech.json"));
        for (caller, artifact, record) in [
            (&acme_admin, &acme_notes, &acme_record),
            (&acme_admin, &acme_only, &acme_record),
            (&globex_admin, &globex_notes, &globex_record),
        ] {
            terms.install(&stores, caller, StoreScope::OwnTenant, artifact, record)?;
        }
        let globex_enabled = stores.enable_for_tenant(&globex_admin, "notes", &globex_record)?;
        assert_eq!(
            globex_enabled.store_dir,
            stores.tenant_root(&globex).join("notes")
        );
        assert!(globex_enabled.privileged);
        let globex_bytes = fs::read(temp.path().join("globex.json"))?;
        let globex_set = enabled_set(&globex_record)?;
        assert_eq!(globex_set, ["notes"]);
        // Enabling writes configuration, never a store: every byte under the
        // store root, the tenants' stores included, stays as it is.
        let stores_before = tree(&server_root)?;

        // acme enables `notes`: its own copy, recorded in its own fragment.
        let enabled = stores.enable_for_tenant(&acme_admin, "notes", &acme_record)?;
        writeln!(log, "acme enable -> {enabled:?}")?;
        assert_eq!(enabled.tenant, acme);
        assert_eq!(
            enabled.store_dir,
            stores.tenant_root(&acme).join("notes"),
            "acme's own tree, not the operator's or globex's"
        );
        assert!(
            !enabled.privileged,
            "judged on acme's skill-only copy, not on the privileged server-wide one"
        );
        assert_eq!(enabled_set(&acme_record)?, ["notes"]);

        // globex's fragment, enabled set and the server-wide copy are untouched.
        assert_eq!(fs::read(temp.path().join("globex.json"))?, globex_bytes);
        assert_eq!(enabled_set(&globex_record)?, globex_set);
        assert_eq!(tree(&server_root)?, stores_before);

        // A tenant without its own copy enables the operator's, for itself only.
        let initech_enabled = stores.enable_for_tenant(&initech_admin, "notes", &initech_record)?;
        assert_eq!(initech_enabled.store_dir, server_root.join("notes"));
        assert!(initech_enabled.privileged);
        assert_eq!(enabled_set(&initech_record)?, ["notes"]);
        assert_eq!(fs::read(temp.path().join("globex.json"))?, globex_bytes);

        // globex cannot enable what only acme installed.
        let refused = stores
            .enable_for_tenant(&globex_admin, "acme-only", &globex_record)
            .expect_err("acme's Extension is not globex's to enable");
        writeln!(log, "globex enable acme-only -> {refused}")?;
        assert!(
            matches!(
                &refused,
                TenantWriteError::NotInstalled { name, tenant: Some(tenant), server_wide: true }
                    if name == "acme-only" && *tenant == globex
            ),
            "{refused:?}"
        );
        assert_eq!(fs::read(temp.path().join("globex.json"))?, globex_bytes);

        // Withdrawing acme's enablement leaves globex's as it was; a second
        // withdrawal finds nothing and commits nothing.
        assert!(stores.disable_for_tenant(&acme_admin, "notes", &acme_record)?);
        assert!(enabled_set(&acme_record)?.is_empty());
        let generation = acme_record.load()?.generation;
        assert!(!stores.disable_for_tenant(&acme_admin, "notes", &acme_record)?);
        assert_eq!(acme_record.load()?.generation, generation);
        assert_eq!(fs::read(temp.path().join("globex.json"))?, globex_bytes);

        // No tenant: nothing to enable for.
        assert!(matches!(
            stores.enable_for_tenant(&StoreCaller::operator(), "notes", &operator_record),
            Err(TenantWriteError::Refused(TenantStoreError::TenantRequired))
        ));
        Ok(())
    });
}

/// Check 6 (UI plugins): each tenant's UI plugins are staged in its own plugin
/// directory. Two tenants install different trees named `notes`, each with a
/// UI plugin of the same id, and the operator a third, server-wide. One
/// tenant's install, enablement, staging and unstaging leave the other
/// tenant's staged plugin, its fragment and its enabled set byte for byte as
/// they were, and never replace the operator's plugin of that id.
#[test]
fn a_tenant_stages_its_ui_plugins_beside_another_tenants_of_the_same_id() {
    logged("tenant-ui-plugin-staging", |log| {
        let temp = tempfile::tempdir()?;
        let server_root = temp.path().join("extensions");
        let plugins_dir = temp.path().join("plugins");
        let registry = Registry::new(temp.path().join("market"));
        let work = temp.path().join("work");
        let terms = Terms::new()?;
        let stores = per_tenant_server(&server_root);
        let (acme, globex) = (TenantId::new("acme")?, TenantId::new("globex")?);
        let (acme_admin, globex_admin) = (
            StoreCaller::tenant_admin(acme.clone()),
            StoreCaller::tenant_admin(globex.clone()),
        );
        let operator_notes = signed_with_ui_plugin(&registry, &work, "notes", "3.0.0", "notes-ui")?;
        let globex_notes = signed_with_ui_plugin(&registry, &work, "notes", "2.0.0", "notes-ui")?;
        let acme_notes = signed_with_ui_plugin(&registry, &work, "notes", "1.0.0", "notes-ui")?;
        let staged_build = |dir: &Path| fs::read_to_string(dir.join("index.js"));

        // The operator's server-wide `notes`, staged where the host finds it.
        let operator = StoreCaller::operator();
        let operator_record = FileFragmentStore::new(temp.path().join("operator.json"));
        terms.install(
            &stores,
            &operator,
            StoreScope::ServerWide,
            &operator_notes,
            &operator_record,
        )?;
        let staged =
            stores.stage_ui_plugins(&operator, StoreScope::ServerWide, "notes", &plugins_dir)?;
        writeln!(log, "operator staged -> {staged:?}")?;
        let operator_plugin = plugins_dir.join("notes-ui");
        assert_eq!(
            staged,
            BTreeMap::from([("notes-ui".to_string(), operator_plugin.clone())])
        );
        assert!(staged_build(&operator_plugin)?.contains("notes@3.0.0"));

        // globex installs, enables and stages its own `notes`.
        let globex_record = FileFragmentStore::new(temp.path().join("globex.json"));
        terms.install(
            &stores,
            &globex_admin,
            StoreScope::OwnTenant,
            &globex_notes,
            &globex_record,
        )?;
        stores.enable_for_tenant(&globex_admin, "notes", &globex_record)?;
        let staged =
            stores.stage_ui_plugins(&globex_admin, StoreScope::OwnTenant, "notes", &plugins_dir)?;
        writeln!(log, "globex staged -> {staged:?}")?;
        let globex_plugins = plugins_dir.join(TENANTS_DIR).join("globex");
        assert_eq!(
            staged,
            BTreeMap::from([("notes-ui".to_string(), globex_plugins.join("notes-ui"))])
        );
        assert!(staged_build(&globex_plugins.join("notes-ui"))?.contains("notes@2.0.0"));

        let globex_staged = tree(&globex_plugins)?;
        let operator_staged = tree(&operator_plugin)?;
        let globex_bytes = fs::read(temp.path().join("globex.json"))?;
        let globex_set = enabled_set(&globex_record)?;
        assert_eq!(globex_set, ["notes"]);
        let unchanged = |step: &str| -> R {
            assert_eq!(
                tree(&globex_plugins)?,
                globex_staged,
                "{step}: globex's staged plugin"
            );
            assert_eq!(
                tree(&operator_plugin)?,
                operator_staged,
                "{step}: the operator's plugin"
            );
            assert_eq!(
                fs::read(temp.path().join("globex.json"))?,
                globex_bytes,
                "{step}: globex's fragment"
            );
            assert_eq!(
                enabled_set(&globex_record)?,
                globex_set,
                "{step}: globex's enabled set"
            );
            Ok(())
        };

        // acme installs, enables and stages a different tree of the same name
        // and plugin id: it lands in acme's own plugin directory.
        let acme_record = FileFragmentStore::new(temp.path().join("acme.json"));
        terms.install(
            &stores,
            &acme_admin,
            StoreScope::OwnTenant,
            &acme_notes,
            &acme_record,
        )?;
        stores.enable_for_tenant(&acme_admin, "notes", &acme_record)?;
        let staged =
            stores.stage_ui_plugins(&acme_admin, StoreScope::OwnTenant, "notes", &plugins_dir)?;
        writeln!(log, "acme staged -> {staged:?}")?;
        let acme_plugin = plugins_dir.join(TENANTS_DIR).join("acme").join("notes-ui");
        assert_eq!(
            staged,
            BTreeMap::from([("notes-ui".to_string(), acme_plugin.clone())])
        );
        assert!(staged_build(&acme_plugin)?.contains("notes@1.0.0"));
        unchanged("acme's stage")?;

        // Each tenant is served its own plugins first, then the server-wide ones.
        assert_eq!(
            stores.plugin_roots(Some(&acme), &plugins_dir),
            [
                plugins_dir.join(TENANTS_DIR).join("acme"),
                plugins_dir.clone()
            ]
        );
        assert_eq!(
            stores.plugin_roots(Some(&globex), &plugins_dir),
            [globex_plugins.clone(), plugins_dir.clone()]
        );
        assert_eq!(
            stores.plugin_roots(None, &plugins_dir),
            std::slice::from_ref(&plugins_dir)
        );

        // A tenant administrator cannot stage into, or unstage from, the
        // server-wide plugin directory.
        for refused in [
            stores
                .stage_ui_plugins(&acme_admin, StoreScope::ServerWide, "notes", &plugins_dir)
                .map(|_| ()),
            stores
                .unstage_ui_plugin(
                    &acme_admin,
                    StoreScope::ServerWide,
                    &plugins_dir,
                    "notes-ui",
                )
                .map(|_| ()),
        ] {
            let refused = refused.expect_err("the server-wide plugins are the operator's");
            writeln!(log, "acme server-wide -> {refused}")?;
            assert!(
                matches!(
                    refused.refusal(),
                    Some(TenantStoreError::ServerWideRequiresOperator { tenant: Some(tenant) })
                        if *tenant == acme
                ),
                "{refused:?}"
            );
        }
        unchanged("acme's refused server-wide writes")?;

        // acme unstages its plugin: only its own directory goes.
        assert!(stores.unstage_ui_plugin(
            &acme_admin,
            StoreScope::OwnTenant,
            &plugins_dir,
            "notes-ui"
        )?);
        assert!(!acme_plugin.exists());
        assert!(!stores.unstage_ui_plugin(
            &acme_admin,
            StoreScope::OwnTenant,
            &plugins_dir,
            "notes-ui"
        )?);
        unchanged("acme's unstage")?;

        // A tenant without its own copy of `notes` has nothing of its own to stage.
        let initech_admin = StoreCaller::tenant_admin(TenantId::new("initech")?);
        let missing = stores
            .stage_ui_plugins(&initech_admin, StoreScope::OwnTenant, "notes", &plugins_dir)
            .expect_err("initech installed no `notes` of its own");
        writeln!(log, "initech stage -> {missing}")?;
        assert!(
            matches!(
                &missing,
                TenantWriteError::NotInstalled { name, tenant: Some(tenant), server_wide: false }
                    if name == "notes" && tenant.as_str() == "initech"
            ),
            "{missing:?}"
        );
        unchanged("initech's refused stage")?;

        // Without the per-tenant store a tenant stages nothing at all.
        let shared = ServerExtensionStores::new(&server_root, ServerTenancy::MultiTenant);
        let refused = shared
            .stage_ui_plugins(&acme_admin, StoreScope::OwnTenant, "notes", &plugins_dir)
            .expect_err("no per-tenant store, no per-tenant staging");
        assert!(
            matches!(
                refused.refusal(),
                Some(TenantStoreError::PerTenantStoreRequired { .. })
            ),
            "{refused:?}"
        );
        unchanged("the refused stage without a per-tenant store")?;
        Ok(())
    });
}

/// Check 7 (UI plugin ids): a UI plugin id names one directory in the stager's
/// own plugin directory and nothing else. A tenant's Extension whose
/// `ah-plugin.json` id climbs into another tenant's directory installs (the
/// payload does not check the id), but staging it is refused before anything
/// is written, and no id given to unstage reaches past the tenant's directory.
#[test]
fn a_tenant_ui_plugin_id_cannot_reach_outside_its_own_plugin_directory() {
    logged("tenant-ui-plugin-id", |log| {
        let temp = tempfile::tempdir()?;
        let server_root = temp.path().join("extensions");
        let plugins_dir = temp.path().join("plugins");
        let registry = Registry::new(temp.path().join("market"));
        let work = temp.path().join("work");
        let terms = Terms::new()?;
        let stores = per_tenant_server(&server_root);
        let (acme_admin, globex_admin) = (
            StoreCaller::tenant_admin(TenantId::new("acme")?),
            StoreCaller::tenant_admin(TenantId::new("globex")?),
        );

        // The operator's and globex's staged `notes-ui`.
        let operator = StoreCaller::operator();
        let operator_notes = signed_with_ui_plugin(&registry, &work, "notes", "3.0.0", "notes-ui")?;
        let operator_record = FileFragmentStore::new(temp.path().join("operator.json"));
        terms.install(
            &stores,
            &operator,
            StoreScope::ServerWide,
            &operator_notes,
            &operator_record,
        )?;
        stores.stage_ui_plugins(&operator, StoreScope::ServerWide, "notes", &plugins_dir)?;
        let globex_notes = signed_with_ui_plugin(&registry, &work, "notes", "2.0.0", "notes-ui")?;
        let globex_record = FileFragmentStore::new(temp.path().join("globex.json"));
        terms.install(
            &stores,
            &globex_admin,
            StoreScope::OwnTenant,
            &globex_notes,
            &globex_record,
        )?;
        stores.stage_ui_plugins(&globex_admin, StoreScope::OwnTenant, "notes", &plugins_dir)?;
        let staged_before = tree(&plugins_dir)?;
        assert!(staged_before.contains_key(".tenants/globex/notes-ui/index.js"));
        assert!(staged_before.contains_key("notes-ui/index.js"));

        // acme's own Extension, whose plugin id names globex's staged plugin.
        let acme_record = FileFragmentStore::new(temp.path().join("acme.json"));
        let sneaky =
            signed_with_ui_plugin(&registry, &work, "sneaky", "1.0.0", "../globex/notes-ui")?;
        terms.install(
            &stores,
            &acme_admin,
            StoreScope::OwnTenant,
            &sneaky,
            &acme_record,
        )?;
        let refused = stores
            .stage_ui_plugins(&acme_admin, StoreScope::OwnTenant, "sneaky", &plugins_dir)
            .expect_err("a plugin id is one directory name");
        writeln!(log, "acme stage sneaky -> {refused}")?;
        assert!(
            matches!(refused, TenantWriteError::Invalid(_)),
            "{refused:?}"
        );
        assert_eq!(
            tree(&plugins_dir)?,
            staged_before,
            "nothing was staged or removed"
        );

        // Neither can an id given to unstage climb out, nor name the tenants'
        // directory, nor a path below one plugin.
        for plugin_id in [
            "../globex/notes-ui",
            "..",
            ".",
            ".tenants",
            "",
            "notes-ui/index.js",
            "../../plugins",
        ] {
            let refused = stores
                .unstage_ui_plugin(&acme_admin, StoreScope::OwnTenant, &plugins_dir, plugin_id)
                .expect_err("a plugin id is one directory name");
            writeln!(log, "acme unstage {plugin_id:?} -> {refused}")?;
            assert!(
                matches!(refused, TenantWriteError::Invalid(_)),
                "{plugin_id:?}: {refused:?}"
            );
        }
        // The operator's unstage reaches no tenant's directory either.
        let refused = stores
            .unstage_ui_plugin(&operator, StoreScope::ServerWide, &plugins_dir, ".tenants")
            .expect_err("the tenants' directory is no plugin");
        assert!(
            matches!(refused, TenantWriteError::Invalid(_)),
            "{refused:?}"
        );
        assert_eq!(tree(&plugins_dir)?, staged_before, "nothing was removed");
        Ok(())
    });
}
