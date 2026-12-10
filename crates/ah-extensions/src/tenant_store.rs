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
//! # The rule
//!
//! [`ServerExtensionStores`] decides where a store write may land. It decides
//! from facts only the server holds, which the server passes in rather than
//! this crate guessing them:
//!
//! - how the server is deployed ([`ServerTenancy`]);
//! - who is writing ([`StoreCaller`], the caller's tenant);
//! - which store the write is for ([`StoreScope`]).
//!
//! On a single-tenant server every write lands in the one server-wide store,
//! exactly as before. On a multi-tenant server a write attributed to a tenant is
//! **refused** with [`TenantStoreError::PerTenantStoreRequired`]: the only store
//! is the one every tenant launches from. This is what `specs/Extensions.md`
//! already promises ("installing an Extension on a multi-tenant server is not
//! offered yet"); this module makes the store APIs enforce it instead of
//! trusting every caller to remember it.
//!
//! The install and revocation entry points that take a bare root
//! ([`crate::install_verified_extension`], [`crate::apply_update`],
//! [`RevocationList::revoke_and_save`],
//! [`RevocationList::merge_entries_for_name`]) keep their meaning for a
//! single-tenant host such as the CLI. A server that may run multi-tenant writes
//! through the methods here, which choose the root, or refuse, first.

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

/// Who asks to write the Extension store: the authenticated caller's tenant, as
/// the server's request context carries it.
///
/// There is deliberately no `Default`: a caller is always stated, never
/// assumed, because an unstated tenant must not read as the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreCaller {
    tenant: Option<TenantId>,
}

impl StoreCaller {
    /// A caller acting for `tenant`, such as an organization's owner or operator.
    pub fn tenant_admin(tenant: TenantId) -> Self {
        Self {
            tenant: Some(tenant),
        }
    }

    /// A caller acting for no tenant: the server's operator.
    pub fn operator() -> Self {
        Self { tenant: None }
    }

    /// The tenant the caller acts for, if any.
    pub fn tenant(&self) -> Option<&TenantId> {
        self.tenant.as_ref()
    }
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
    /// revocation list are server-wide.
    #[error(
        "refusing to install, update, remove or revoke an Extension for tenant '{tenant}': \
         this server is multi-tenant and its Extension store and revocation list are \
         server-wide, so the write would change what every tenant launches; a tenant's \
         Extension writes need a per-tenant store"
    )]
    PerTenantStoreRequired {
        /// The tenant the refused write was for.
        tenant: TenantId,
    },
    /// A write for the caller's own tenant from a caller that has none.
    #[error(
        "refusing a tenant-scoped Extension store write: the caller acts for no tenant \
         (a server operator writes the server-wide store instead)"
    )]
    TenantRequired,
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

/// The installed Extension store of one server, with the tenancy rules that say
/// where each write may land.
#[derive(Debug, Clone)]
pub struct ServerExtensionStores {
    /// The writable server-wide root: `$AH_HOME/extensions` in production.
    server_root: PathBuf,
    tenancy: ServerTenancy,
}

impl ServerExtensionStores {
    /// The stores of a server deployed as `tenancy`, whose server-wide store is
    /// `server_root`.
    pub fn new(server_root: impl Into<PathBuf>, tenancy: ServerTenancy) -> Self {
        Self {
            server_root: server_root.into(),
            tenancy,
        }
    }

    /// The stores rooted at this process's Extension store
    /// ([`crate::extensions_store_root`]).
    ///
    /// # Panics
    ///
    /// When no Agent Harbor configuration directory can be resolved, as
    /// [`crate::extensions_store_root`] does.
    pub fn from_ah_home(tenancy: ServerTenancy) -> Self {
        Self::new(crate::store::extensions_store_root(), tenancy)
    }

    /// How the server is deployed.
    pub fn tenancy(&self) -> ServerTenancy {
        self.tenancy
    }

    /// The server-wide store root.
    pub fn server_root(&self) -> &Path {
        &self.server_root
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
            ServerTenancy::MultiTenant => match (caller.tenant(), scope) {
                // Whatever the scope, a tenant's write would land in the store
                // every tenant launches from.
                (Some(tenant), _) => Err(TenantStoreError::PerTenantStoreRequired {
                    tenant: tenant.clone(),
                }),
                (None, StoreScope::ServerWide) => Ok(self.server_root.clone()),
                (None, StoreScope::OwnTenant) => Err(TenantStoreError::TenantRequired),
            },
        }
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
        let stores = ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant);
        let acme = StoreCaller::tenant_admin(tenant("acme"));
        for scope in [StoreScope::OwnTenant, StoreScope::ServerWide] {
            assert_eq!(
                stores.write_root(&acme, scope),
                Err(TenantStoreError::PerTenantStoreRequired {
                    tenant: tenant("acme")
                }),
                "{scope:?}"
            );
        }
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
