// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenancy for the installed Extension store and the launch revocation list.
//!
//! # Why this exists
//!
//! A launch resolves each Extension name to a directory in the installed store
//! and refuses a version the store's `revocations.toml` names
//! ([`crate::revocation`]). It does not pin the revision an install recorded:
//! a launch runs whatever the store holds under that name when the session
//! starts (`specs/REST-Service/API.md`: a relaunch "resolves the stored request
//! again against the Extension store of that moment"). With one tenant, that is
//! the intended model. On a multi-tenant server the store (`$AH_HOME/extensions`)
//! and its revocation list are **server-wide**. An install or a revocation
//! written there for one organization would change what every organization
//! launches, and one organization's administrator could withdraw an Extension
//! for all of them.
//!
//! # Writes
//!
//! [`ServerExtensionStores`] decides where a store write may land. It decides
//! from facts only the server holds, which the server passes in rather than
//! this crate guessing them:
//!
//! - how the server is deployed ([`ServerTenancy`]);
//! - whether it keeps a store per tenant ([`PerTenantStore`]);
//! - who is writing ([`StoreCaller`]: the caller's tenant, and whether the
//!   caller is the server operator);
//! - which store the write is for ([`StoreScope`]).
//!
//! On a single-tenant server every write lands in the one server-wide store,
//! exactly as before. On a multi-tenant server:
//!
//! - a write for the caller's own tenant lands in that tenant's store,
//!   `<server root>/.tenants/<tenant id>/`, holding its installed trees and its
//!   own `revocations.toml`;
//! - while the per-tenant store is disabled, or not configured at all, that
//!   write is **refused** with [`TenantStoreError::PerTenantStoreRequired`],
//!   because the only store is the one every tenant launches from. This is what
//!   `specs/Extensions.md` promises today ("installing an Extension on a
//!   multi-tenant server is not offered yet"). The per-tenant store is opt-in
//!   so that a server turns it on only once its launch path reads it;
//! - a write to the server-wide store is the **server operator's** alone; a
//!   tenant's administrator is refused with
//!   [`TenantStoreError::ServerWideRequiresOperator`].
//!
//! # Launch
//!
//! A launch for a tenant resolves Extension names in that tenant's store first
//! and then in the server-wide store ([`ServerExtensionStores::launch_roots`]),
//! the way `specs/Plugin-Framework.md` layers a tenant's namespace over the
//! shared one, which is read-only from a tenant context. A tenant's own install
//! therefore shadows an operator's Extension of the same name for that tenant's
//! launches, and for no one else's. Revocations only accumulate
//! ([`ServerExtensionStores::launch_revocations`]): the server-wide list binds
//! every tenant, a tenant's list binds that tenant alone, and nothing a tenant
//! writes can lift an operator's revocation. No tenant's store is ever read for
//! another tenant: tenant ids and Extension names are single path components,
//! so no name resolves outside the root it is looked up in
//! ([`crate::store::DirExtensionStore`]).
//!
//! The install and revocation entry points that take a bare root
//! ([`crate::install_verified_extension`], [`crate::apply_update`],
//! [`RevocationList::revoke_and_save`],
//! [`RevocationList::merge_entries_for_name`]) keep their meaning for a
//! single-tenant host such as the CLI. A server that may run multi-tenant writes
//! through the methods here, which choose the root, or refuse, first, and
//! launches from [`ServerExtensionStores::launch_roots`] and
//! [`ServerExtensionStores::launch_revocations`].

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::Context;

use crate::grants::{RepositoryNarrowing, RuntimeSupport, TrustedGrants};
use crate::install::{
    FragmentStore, InstallError, InstallOutcome, InstallRequest, install_verified_extension,
};
use crate::market::VerifiedArtifact;
use crate::revocation::RevocationList;
use crate::store::DirExtensionStore;
use crate::update::{PlannedUpdate, UpdateError, apply_update};
use crate::update_policy::{CheckStatus, HardCheck};

/// The longest [`TenantId`] accepted, in bytes.
pub const MAX_TENANT_ID_LEN: usize = 128;

/// The id of a tenant (an organization) on a multi-tenant server.
///
/// A tenant's store is a directory named by this id, so the id is validated as
/// one portable path component: 1 to [`MAX_TENANT_ID_LEN`] bytes of lowercase
/// ASCII letters, digits, `-` and `_`. That covers the server's canonical
/// (lowercase, hyphenated) UUIDs, tenant zero included. Upper case is refused
/// rather than folded. Two ids that differ only in case can then never share a
/// directory on a case-insensitive filesystem, and a non-canonical spelling of
/// one UUID is reported rather than silently splitting that tenant's store in
/// two. A `.` is never accepted, so no id can name `.`, `..` or a hidden
/// directory.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TenantId(String);

impl TenantId {
    /// Validate `id` as a tenant id.
    pub fn new(id: impl Into<String>) -> Result<Self, TenantStoreError> {
        let id = id.into();
        let reason = if id.is_empty() {
            Some("it is empty")
        } else if id.len() > MAX_TENANT_ID_LEN {
            Some("it is longer than 128 bytes")
        } else if !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            Some("only lowercase ASCII letters, digits, '-' and '_' are allowed")
        } else if crate::payload::validate_component(&id).is_err() {
            // The charset above already excludes separators and dots; what is
            // left for the shared portability rule is a DOS device name
            // (`nul`, `com1`, ...), which no directory on Windows may take.
            Some("it is a reserved device name")
        } else {
            None
        };
        match reason {
            None => Ok(Self(id)),
            Some(reason) => Err(TenantStoreError::InvalidTenantId {
                // The id is echoed in the refusal; bound what one bad value
                // can put into a log line or an HTTP problem body.
                id: id.chars().take(MAX_TENANT_ID_LEN).collect(),
                reason,
            }),
        }
    }

    /// The id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for TenantId {
    type Err = TenantStoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl AsRef<str> for TenantId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// How the server that holds the Extension store is deployed, as its own
/// configuration states it (the REST server's `DeploymentMode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ServerTenancy {
    /// One tenant: a developer's machine, or a server for one organization. The
    /// store is server-wide and every write lands there.
    #[default]
    SingleTenant,
    /// Several tenants share the server and its `$AH_HOME`.
    MultiTenant,
}

/// Who asks to write the Extension store: the authenticated caller's tenant and
/// whether the caller is the server operator, as the server's request context
/// carries them.
///
/// "Operator" here means the operator of the whole server, who may change what
/// every tenant launches. It is not an organization's `operator` role, which
/// administers one tenant and is a tenant administrator here.
///
/// There is deliberately no `Default`: a caller is always stated, never
/// assumed, because an unstated caller must not read as the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreCaller {
    tenant: Option<TenantId>,
    operator: bool,
}

impl StoreCaller {
    /// A caller acting for `tenant` (if any) who is, or is not, the server
    /// operator.
    pub fn new(tenant: Option<TenantId>, operator: bool) -> Self {
        Self { tenant, operator }
    }

    /// A caller acting for `tenant` who is not the server operator, such as an
    /// organization's owner or operator.
    pub fn tenant_admin(tenant: TenantId) -> Self {
        Self::new(Some(tenant), false)
    }

    /// The server operator, acting for no tenant.
    pub fn operator() -> Self {
        Self::new(None, true)
    }

    /// The tenant the caller acts for, if any.
    pub fn tenant(&self) -> Option<&TenantId> {
        self.tenant.as_ref()
    }

    /// Whether the caller is the server operator.
    pub fn is_operator(&self) -> bool {
        self.operator
    }
}

/// Whether a multi-tenant server keeps an Extension store and a revocation list
/// per tenant. A single-tenant server ignores it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PerTenantStore {
    /// Not configured, or turned off: the only store is server-wide, so every
    /// write for a tenant is refused.
    #[default]
    Disabled,
    /// Each tenant writes, and launches from, its own store under the server
    /// root, over the operator's server-wide store.
    Enabled,
}

/// Which store a write is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreScope {
    /// The caller's own tenant: what an organization's install or revocation
    /// is for.
    OwnTenant,
    /// The server-wide store that every tenant launches from.
    ServerWide,
}

/// Why a store write was refused before anything was written.
///
/// Every variant is a policy refusal, not an I/O failure: the request was well
/// formed and the store untouched. A server maps it to a client error (`403`),
/// never to a retryable `5xx`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TenantStoreError {
    /// The id given for a tenant cannot name a tenant's store.
    #[error("invalid tenant id '{id}': {reason}")]
    InvalidTenantId {
        /// The rejected id (at most [`MAX_TENANT_ID_LEN`] characters of it).
        id: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// A tenant's write on a multi-tenant server whose only Extension store and
    /// revocation list are server-wide: the per-tenant store is disabled or not
    /// configured.
    #[error(
        "refusing to install, update, remove or revoke an Extension for tenant '{tenant}': \
         this server is multi-tenant and its Extension store and revocation list are \
         server-wide, so the write would change what every tenant launches; a tenant's \
         Extension writes need the per-tenant store, which this server has not enabled"
    )]
    PerTenantStoreRequired {
        /// The tenant the refused write was for.
        tenant: TenantId,
    },
    /// A write to the server-wide store by a caller who is not the server
    /// operator, on a multi-tenant server.
    #[error(
        "refusing to write the server-wide Extension store or revocation list for {}: only \
         the server operator may change what every tenant launches",
        caller_phrase(.tenant)
    )]
    ServerWideRequiresOperator {
        /// The tenant the caller acts for, if any.
        tenant: Option<TenantId>,
    },
    /// A write for the caller's own tenant from a caller that has none.
    #[error(
        "refusing a tenant-scoped Extension store write: the caller acts for no tenant \
         (a server operator writes the server-wide store instead)"
    )]
    TenantRequired,
}

/// How a refusal names the caller.
fn caller_phrase(tenant: &Option<TenantId>) -> String {
    match tenant {
        Some(tenant) => format!("a caller acting for tenant '{tenant}'"),
        None => "a caller acting for no tenant".to_string(),
    }
}

/// A store write that was refused, or allowed and then failed.
#[derive(Debug, thiserror::Error)]
pub enum TenantWriteError {
    /// The tenancy rules refused the write; nothing was written.
    #[error(transparent)]
    Refused(#[from] TenantStoreError),
    /// The install transaction refused or failed, with its usual guarantees
    /// ([`crate::install`]).
    #[error(transparent)]
    Install(#[from] InstallError),
    /// The update was refused or failed ([`crate::update`]).
    #[error(transparent)]
    Update(#[from] UpdateError),
    /// Reading or writing the store or a revocation list failed.
    #[error("{0:#}")]
    Store(anyhow::Error),
}

impl TenantWriteError {
    /// The tenancy refusal, when that is why the write did not happen.
    pub fn refusal(&self) -> Option<&TenantStoreError> {
        match self {
            Self::Refused(refusal) => Some(refusal),
            _ => None,
        }
    }
}

/// An install whose store root the tenancy rules choose: an [`InstallRequest`]
/// without its `store_root`. Each field means exactly what it means there.
pub struct TenantInstallRequest<'a> {
    /// Immutable verified evidence for exactly the bytes to install.
    pub artifact: &'a VerifiedArtifact,
    /// Owner-scope fragment the transaction commits into.
    pub fragment: &'a dyn FragmentStore,
    /// Owner approvals.
    pub owner: &'a TrustedGrants,
    /// Administrator ceiling.
    pub admin: &'a TrustedGrants,
    /// Repository input; may narrow or select, never approve or widen.
    pub repository: &'a RepositoryNarrowing,
    /// What each runtime declares it can confine.
    pub runtime: &'a RuntimeSupport,
    /// Fresh activation checks.
    pub checks: &'a BTreeMap<HardCheck, CheckStatus>,
}

impl<'a> TenantInstallRequest<'a> {
    /// The [`InstallRequest`] for the store root the rules chose.
    fn at<'r>(self, store_root: &'r Path) -> InstallRequest<'r>
    where
        'a: 'r,
    {
        InstallRequest {
            artifact: self.artifact,
            store_root,
            fragment: self.fragment,
            owner: self.owner,
            admin: self.admin,
            repository: self.repository,
            runtime: self.runtime,
            checks: self.checks,
        }
    }
}

/// The directory, under the server-wide root, that holds one store per tenant.
///
/// Its leading `.` keeps it out of every Extension namespace: no Extension name
/// contains a `.`, so no store lookup or listing of the server-wide root can
/// reach it ([`crate::store::DirExtensionStore`]).
pub const TENANTS_DIR: &str = ".tenants";

/// The installed Extension store of one server, with the tenancy rules that say
/// where each write may land and what each launch reads.
#[derive(Debug, Clone)]
pub struct ServerExtensionStores {
    /// The writable server-wide root: `$AH_HOME/extensions` in production.
    server_root: PathBuf,
    /// Further server-wide roots a launch reads after `server_root` but nothing
    /// writes: the legacy `$AH_HOME/extras`.
    legacy_roots: Vec<PathBuf>,
    tenancy: ServerTenancy,
    per_tenant: PerTenantStore,
}

impl ServerExtensionStores {
    /// The stores of a server deployed as `tenancy`, whose server-wide store is
    /// `server_root`, with the per-tenant store disabled.
    pub fn new(server_root: impl Into<PathBuf>, tenancy: ServerTenancy) -> Self {
        Self {
            server_root: server_root.into(),
            legacy_roots: Vec::new(),
            tenancy,
            per_tenant: PerTenantStore::Disabled,
        }
    }

    /// The stores rooted at this process's Extension store
    /// ([`crate::extensions_store_root`]), with the legacy roots
    /// [`crate::extensions_store_roots`] also searches.
    ///
    /// # Panics
    ///
    /// When no Agent Harbor configuration directory can be resolved, as
    /// [`crate::extensions_store_root`] does.
    pub fn from_ah_home(tenancy: ServerTenancy) -> Self {
        let server_root = crate::store::extensions_store_root();
        let legacy = crate::store::extensions_store_roots()
            .into_iter()
            .filter(|root| *root != server_root)
            .collect();
        Self::new(server_root, tenancy).with_legacy_roots(legacy)
    }

    /// The same stores with server-wide `roots` a launch reads after the
    /// server root, highest priority first. Nothing is ever written there.
    pub fn with_legacy_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.legacy_roots = roots;
        self
    }

    /// The same stores with the per-tenant store `per_tenant`.
    pub fn with_per_tenant_store(mut self, per_tenant: PerTenantStore) -> Self {
        self.per_tenant = per_tenant;
        self
    }

    /// How the server is deployed.
    pub fn tenancy(&self) -> ServerTenancy {
        self.tenancy
    }

    /// Whether the server keeps a store per tenant.
    pub fn per_tenant_store(&self) -> PerTenantStore {
        self.per_tenant
    }

    /// The server-wide store root.
    pub fn server_root(&self) -> &Path {
        &self.server_root
    }

    /// The root of `tenant`'s own store: `<server root>/.tenants/<tenant>`.
    /// It is used only while the per-tenant store is enabled on a multi-tenant
    /// server.
    pub fn tenant_root(&self, tenant: &TenantId) -> PathBuf {
        self.server_root.join(TENANTS_DIR).join(tenant.as_str())
    }

    /// The store root a write by `caller` for `scope` lands in: the directory an
    /// install materializes `<name>/` into, and whose `revocations.toml` a
    /// revocation edits. Refused when the write would reach a store the caller
    /// may not change.
    pub fn write_root(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
    ) -> Result<PathBuf, TenantStoreError> {
        match self.tenancy {
            // One tenant: the server-wide store is that tenant's store.
            ServerTenancy::SingleTenant => Ok(self.server_root.clone()),
            ServerTenancy::MultiTenant => match scope {
                // What every tenant launches is the operator's to change.
                StoreScope::ServerWide if caller.is_operator() => Ok(self.server_root.clone()),
                StoreScope::ServerWide => Err(TenantStoreError::ServerWideRequiresOperator {
                    tenant: caller.tenant().cloned(),
                }),
                StoreScope::OwnTenant => {
                    let tenant = caller.tenant().ok_or(TenantStoreError::TenantRequired)?;
                    match self.per_tenant {
                        PerTenantStore::Enabled => Ok(self.tenant_root(tenant)),
                        // No store of its own: the write would land in the
                        // store every tenant launches from.
                        PerTenantStore::Disabled => Err(TenantStoreError::PerTenantStoreRequired {
                            tenant: tenant.clone(),
                        }),
                    }
                }
            },
        }
    }

    /// The tenant store a launch for `tenant` reads before the server-wide one:
    /// only a multi-tenant server with the per-tenant store enabled has one.
    fn tenant_launch_root(&self, tenant: Option<&TenantId>) -> Option<PathBuf> {
        match (self.tenancy, self.per_tenant, tenant) {
            (ServerTenancy::MultiTenant, PerTenantStore::Enabled, Some(tenant)) => {
                Some(self.tenant_root(tenant))
            }
            _ => None,
        }
    }

    /// The store roots a launch for `tenant` resolves Extension names in,
    /// highest priority first: the tenant's own store (multi-tenant, per-tenant
    /// store enabled), then the server-wide root, then the legacy roots. A
    /// launch for no tenant reads the server-wide roots alone. Hand these to
    /// [`crate::builtin::InstalledWithBuiltins::new`] or
    /// [`DirExtensionStore::new`].
    pub fn launch_roots(&self, tenant: Option<&TenantId>) -> Vec<PathBuf> {
        let mut roots = Vec::with_capacity(2 + self.legacy_roots.len());
        roots.extend(self.tenant_launch_root(tenant));
        roots.push(self.server_root.clone());
        roots.extend(self.legacy_roots.iter().cloned());
        roots
    }

    /// The installed store a launch for `tenant` resolves names in
    /// ([`Self::launch_roots`]).
    pub fn launch_store(&self, tenant: Option<&TenantId>) -> DirExtensionStore {
        DirExtensionStore::new(self.launch_roots(tenant))
    }

    /// The revocations a launch for `tenant` honours: the server-wide list, plus
    /// the tenant's own list when it has a store of its own. Either list
    /// failing to load fails the whole read, as [`RevocationList::load`] does,
    /// so corrupt policy never reads as "nothing revoked".
    pub fn launch_revocations(&self, tenant: Option<&TenantId>) -> anyhow::Result<RevocationList> {
        let mut list = RevocationList::load_from_root(&self.server_root)?;
        if let Some(root) = self.tenant_launch_root(tenant) {
            list.revocations.extend(RevocationList::load_from_root(&root)?.revocations);
        }
        Ok(list)
    }

    /// Install one verified Extension ([`install_verified_extension`]) into the
    /// store `caller` may write for `scope`.
    pub fn install(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
        request: TenantInstallRequest<'_>,
    ) -> Result<InstallOutcome, TenantWriteError> {
        let root = self.write_root(caller, scope)?;
        Ok(install_verified_extension(request.at(&root))?)
    }

    /// Apply a planned update ([`apply_update`]) in the store `caller` may write
    /// for `scope`.
    pub fn update(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
        plan: &PlannedUpdate,
        request: TenantInstallRequest<'_>,
    ) -> Result<InstallOutcome, TenantWriteError> {
        let root = self.write_root(caller, scope)?;
        Ok(apply_update(plan, request.at(&root))?)
    }

    /// Revoke `name@version` (optionally one `content_hash` build) in the
    /// launch revocation list of the store `caller` may write for `scope`
    /// ([`RevocationList::revoke_and_save`]). Returns the resulting list.
    pub fn revoke(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
        name: &str,
        version: &str,
        content_hash: Option<String>,
        reason: Option<String>,
    ) -> Result<RevocationList, TenantWriteError> {
        let root = self.write_root(caller, scope)?;
        RevocationList::revoke_and_save(&root, name, version, content_hash, reason)
            .map_err(TenantWriteError::Store)
    }

    /// Fold a registry's revocations for the installed Extension `name` into the
    /// launch revocation list of the store `caller` may write for `scope`
    /// ([`RevocationList::merge_entries_for_name`], the install-time
    /// propagation). Returns the number of entries added.
    pub fn merge_revocations_for_name(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
        incoming: &RevocationList,
        name: &str,
    ) -> Result<usize, TenantWriteError> {
        let root = self.write_root(caller, scope)?;
        RevocationList::merge_entries_for_name(&root, incoming, name)
            .map_err(TenantWriteError::Store)
    }

    /// Delete the installed tree of `name` from the store `caller` may write for
    /// `scope`. Returns whether there was one to delete.
    pub fn purge(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
        name: &str,
    ) -> Result<bool, TenantWriteError> {
        let root = self.write_root(caller, scope)?;
        // The same lookup a launch uses, confined to this one root.
        let Some(dir) = DirExtensionStore::new(vec![root]).extension_dir(name) else {
            return Ok(false);
        };
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("failed to purge store dir {}", dir.display()))
            .map_err(TenantWriteError::Store)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(id: &str) -> TenantId {
        TenantId::new(id).expect("valid tenant id")
    }

    #[test]
    fn tenant_ids_are_one_canonical_portable_component() {
        for ok in [
            "00000000-0000-0000-0000-000000000000",
            "5f1c3a9e-2b7d-4e8f-9a10-1b2c3d4e5f60",
            "acme",
            "acme_corp-2",
        ] {
            assert_eq!(tenant(ok).as_str(), ok, "{ok} is a tenant id");
        }
        let long = "a".repeat(MAX_TENANT_ID_LEN + 1);
        for bad in [
            "",
            ".",
            "..",
            ".tenants",
            "a/b",
            "a\\b",
            "../acme",
            "Acme",
            "5F1C3A9E-2B7D-4E8F-9A10-1B2C3D4E5F60",
            "{5f1c3a9e-2b7d-4e8f-9a10-1b2c3d4e5f60}",
            "urn:uuid:5f1c3a9e",
            "acme corp",
            "nul",
            "com1",
            "ac\u{e9}me",
            long.as_str(),
        ] {
            let error = TenantId::new(bad).expect_err(bad);
            assert!(
                matches!(error, TenantStoreError::InvalidTenantId { .. }),
                "{bad:?}: {error}"
            );
        }
        assert_eq!(
            "acme".parse::<TenantId>().map(|t| t.to_string()).ok().as_deref(),
            Some("acme")
        );
    }

    #[test]
    fn single_tenant_writes_land_in_the_server_wide_store() {
        let stores = ServerExtensionStores::new("/srv/ext", ServerTenancy::SingleTenant);
        for caller in [
            StoreCaller::operator(),
            StoreCaller::tenant_admin(tenant("acme")),
        ] {
            for scope in [StoreScope::OwnTenant, StoreScope::ServerWide] {
                assert_eq!(
                    stores.write_root(&caller, scope),
                    Ok(PathBuf::from("/srv/ext")),
                    "{caller:?} {scope:?}"
                );
            }
        }
    }

    #[test]
    fn multi_tenant_writes_for_a_tenant_are_refused_while_the_store_is_server_wide() {
        for stores in [
            ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant),
            ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant)
                .with_per_tenant_store(PerTenantStore::Disabled),
        ] {
            let acme = StoreCaller::tenant_admin(tenant("acme"));
            assert_eq!(
                stores.write_root(&acme, StoreScope::OwnTenant),
                Err(TenantStoreError::PerTenantStoreRequired {
                    tenant: tenant("acme")
                })
            );
            // An operator acting for a tenant has no tenant store to write
            // either.
            assert_eq!(
                stores.write_root(
                    &StoreCaller::new(Some(tenant("acme")), true),
                    StoreScope::OwnTenant
                ),
                Err(TenantStoreError::PerTenantStoreRequired {
                    tenant: tenant("acme")
                })
            );
            assert_eq!(
                stores.write_root(&acme, StoreScope::ServerWide),
                Err(TenantStoreError::ServerWideRequiresOperator {
                    tenant: Some(tenant("acme"))
                })
            );
            assert_eq!(
                stores.write_root(&StoreCaller::operator(), StoreScope::ServerWide),
                Ok(PathBuf::from("/srv/ext"))
            );
            assert_eq!(
                stores.write_root(&StoreCaller::operator(), StoreScope::OwnTenant),
                Err(TenantStoreError::TenantRequired)
            );
        }
    }

    #[test]
    fn multi_tenant_per_tenant_writes_land_in_the_callers_tenant_store() {
        let stores = ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant)
            .with_per_tenant_store(PerTenantStore::Enabled);
        let acme_root = PathBuf::from("/srv/ext/.tenants/acme");
        assert_eq!(
            stores.write_root(
                &StoreCaller::tenant_admin(tenant("acme")),
                StoreScope::OwnTenant
            ),
            Ok(acme_root.clone())
        );
        // The operator may act within a tenant, and may write server-wide.
        assert_eq!(
            stores.write_root(
                &StoreCaller::new(Some(tenant("acme")), true),
                StoreScope::OwnTenant
            ),
            Ok(acme_root)
        );
        assert_eq!(
            stores.write_root(
                &StoreCaller::new(Some(tenant("acme")), true),
                StoreScope::ServerWide
            ),
            Ok(PathBuf::from("/srv/ext"))
        );
        // Nobody else writes server-wide, with or without a tenant.
        for caller in [
            StoreCaller::tenant_admin(tenant("acme")),
            StoreCaller::new(None, false),
        ] {
            assert!(
                matches!(
                    stores.write_root(&caller, StoreScope::ServerWide),
                    Err(TenantStoreError::ServerWideRequiresOperator { .. })
                ),
                "{caller:?}"
            );
        }
        assert_eq!(
            stores.write_root(&StoreCaller::new(None, false), StoreScope::OwnTenant),
            Err(TenantStoreError::TenantRequired)
        );
    }

    #[test]
    fn a_tenant_launch_reads_its_own_store_over_the_server_wide_roots() {
        let legacy = vec![PathBuf::from("/srv/extras")];
        let per_tenant = ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant)
            .with_per_tenant_store(PerTenantStore::Enabled)
            .with_legacy_roots(legacy.clone());
        assert_eq!(
            per_tenant.launch_roots(Some(&tenant("acme"))),
            [
                PathBuf::from("/srv/ext/.tenants/acme"),
                PathBuf::from("/srv/ext"),
                PathBuf::from("/srv/extras"),
            ]
        );
        let server_wide = [PathBuf::from("/srv/ext"), PathBuf::from("/srv/extras")];
        assert_eq!(per_tenant.launch_roots(None), server_wide);
        // No tenant store is read while there is none to write.
        for stores in [
            ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant),
            ServerExtensionStores::new("/srv/ext", ServerTenancy::SingleTenant)
                .with_per_tenant_store(PerTenantStore::Enabled),
        ] {
            assert_eq!(
                stores.with_legacy_roots(legacy.clone()).launch_roots(Some(&tenant("acme"))),
                server_wide
            );
        }
    }
}
