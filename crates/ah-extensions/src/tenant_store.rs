// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenancy for the installed Extension store, the launch revocation list, the
//! enablement configuration and the staged UI plugins.
//!
//! # Why this exists
//!
//! A launch resolves each Extension name to a directory in the installed store
//! and refuses a version the store's `revocations.toml` names
//! ([`crate::revocation`]). It does not pin the revision an install recorded:
//! a launch runs whatever the store holds under that name when the session
//! starts (`specs/REST-Service/API.md`: a relaunch "resolves the stored request
//! again against the Extension store of that moment"). With one tenant, that is
//! the intended model. On a multi-tenant server, three things an install writes
//! are **server-wide**, and every organization reads them:
//!
//! - the store (`$AH_HOME/extensions`) and its revocation list: an install or a
//!   revocation for one organization would change what every organization
//!   launches, and one organization's administrator could withdraw an Extension
//!   for all of them;
//! - the server's own configuration, whose `[extensions] default` set every
//!   organization's sessions merge: enabling an Extension there for one
//!   organization enables it for all;
//! - the plugin host's plugins directory, where a UI plugin is staged under its
//!   plugin id: one organization's plugin would replace, or block, another's of
//!   the same id.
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
//!   multi-tenant server is not offered yet");
//! - a write to the server-wide store is the **server operator's** alone; a
//!   tenant's administrator is refused with
//!   [`TenantStoreError::ServerWideRequiresOperator`].
//!
//! # Enablement
//!
//! Enabling an Extension is configuration. [`ServerExtensionStores::enablement_target`]
//! says where it goes. On a single-tenant server, and for the operator
//! enabling an Extension for every tenant, that is the server's own
//! configuration ([`crate::manage::add_extra`]). A tenant on a multi-tenant
//! server enables in **its own** `extensions` configuration fragment
//! ([`ServerExtensionStores::enable_for_tenant`],
//! [`ServerExtensionStores::disable_for_tenant`]): the same per-organization
//! fragment an install records its grants in, which only that tenant's sessions
//! merge. The name is resolved the way the tenant's launches resolve it, its
//! own store first, so a tenant enables, and is warned about, its own copy of
//! an Extension and never another tenant's.
//!
//! # UI plugins
//!
//! A UI plugin of an Extension in the server-wide store is staged at
//! `<plugins dir>/<plugin id>`, where the plugin host discovers it. One of a
//! tenant's own Extensions is staged at
//! `<plugins dir>/.tenants/<tenant id>/<plugin id>`
//! ([`ServerExtensionStores::plugin_stage_root`],
//! [`ServerExtensionStores::stage_ui_plugins`],
//! [`ServerExtensionStores::unstage_ui_plugin`]). Staging and unstaging touch
//! that one directory: two tenants' plugins of one id never replace or block
//! each other, and an operator's plugin is never replaced by a tenant's. A
//! plugin id that is not one plain path component is refused, so no id reaches
//! another tenant's directory. The plugin host discovers only
//! `<plugins dir>/<plugin id>`, so a tenant's staged plugin is inert until the
//! host serves each tenant its own plugins first and then the server-wide ones
//! ([`ServerExtensionStores::plugin_roots`]).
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
//! # What a multi-tenant server must do
//!
//! The entry points that take a bare root or the server's own configuration
//! ([`crate::install_verified_extension`], [`crate::apply_update`],
//! [`RevocationList::revoke_and_save`],
//! [`RevocationList::merge_entries_for_name`], [`crate::manage::add_extra`],
//! [`crate::manage::remove_extra`], [`crate::manage::install_extra`]) keep
//! their meaning for a single-tenant host such as the CLI. A multi-tenant
//! server must not call them for a tenant: nothing in them knows whose write it
//! is. It writes, enables and stages through the methods here, which choose
//! the place, or refuse, first, and launches from
//! [`ServerExtensionStores::launch_roots`] and
//! [`ServerExtensionStores::launch_revocations`]. Until every one of those
//! paths does, the per-tenant store stays [`PerTenantStore::Disabled`], so
//! each tenant write is refused rather than half-isolated.
//!
//! Turning the per-tenant store on does not move what is already server-wide.
//! A server that ran multi-tenant before these rules may hold trees, enablement
//! and revocations that tenants wrote to the server-wide store, and those now
//! bind every tenant as the operator's. Its operator reviews the server-wide
//! store, the server's `[extensions]` configuration and the plugins directory
//! first; each organization's install records (`extensions.<name>.installed`
//! in its fragment) say which organization installed which name.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::Context;

use crate::grants::{RepositoryNarrowing, RuntimeSupport, TrustedGrants};
use crate::install::{
    FragmentGeneration, FragmentStore, InstallError, InstallOutcome, InstallRequest,
    install_verified_extension,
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
    ///
    /// Safe only once the server writes, enables, stages UI plugins and
    /// launches for tenants through [`ServerExtensionStores`] and nothing else,
    /// and once its operator has reviewed what tenants may already have written
    /// server-wide (the module documentation, "What a multi-tenant server must
    /// do"). Before that, a tenant's install would be isolated in the store but
    /// not in the configuration or the plugins directory.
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

/// Where an Extension's enablement is written
/// ([`ServerExtensionStores::enablement_target`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnablementTarget {
    /// The server's own configuration (`[extensions] default` in its config
    /// files, [`crate::manage::add_extra`]). Every tenant of a multi-tenant
    /// server merges it, so only a single-tenant server and the operator
    /// write it.
    ServerConfig,
    /// The tenant's own `extensions` configuration fragment
    /// (`extensions.<name>.enabled`, [`ServerExtensionStores::enable_for_tenant`]),
    /// which only that tenant's sessions merge.
    TenantFragment(TenantId),
}

/// What [`ServerExtensionStores::enable_for_tenant`] enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantEnablement {
    /// The tenant whose fragment now enables the Extension.
    pub tenant: TenantId,
    /// The directory the tenant's launches resolve the Extension to: its own
    /// store's copy when it has one, else the server-wide copy.
    pub store_dir: PathBuf,
    /// Whether that copy is privileged ([`crate::Extension::is_privileged`]),
    /// for the caller's warning.
    pub privileged: bool,
    /// The fragment's generation once the enablement is in it.
    pub generation: FragmentGeneration,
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
    /// No store searched holds an Extension of that name; nothing was written.
    #[error("{}", not_installed_phrase(.name, .tenant, .server_wide))]
    NotInstalled {
        /// The Extension name asked for.
        name: String,
        /// The tenant whose own store was searched, if one was.
        tenant: Option<TenantId>,
        /// Whether the server-wide store was searched.
        server_wide: bool,
    },
    /// The Extension or UI plugin is installed but cannot be used as asked
    /// (an unloadable manifest, a part this host cannot run, a UI plugin id
    /// that cannot name a directory); nothing was written.
    #[error("{0:#}")]
    Invalid(anyhow::Error),
    /// Reading or committing the tenant's `extensions` configuration fragment
    /// failed; a conflict means another write committed first and nothing of
    /// this one was kept ([`crate::install::FragmentStore`]).
    #[error(transparent)]
    Fragment(InstallError),
    /// Reading or writing the store or a revocation list failed.
    #[error("{0:#}")]
    Store(anyhow::Error),
}

/// How a [`TenantWriteError::NotInstalled`] names what was searched.
fn not_installed_phrase(name: &str, tenant: &Option<TenantId>, server_wide: &bool) -> String {
    match (tenant, server_wide) {
        (Some(tenant), true) => format!(
            "Extension '{name}' is installed neither in the store of tenant '{tenant}' nor in \
             the server-wide store"
        ),
        (Some(tenant), false) => {
            format!("Extension '{name}' is not installed in the store of tenant '{tenant}'")
        }
        (None, _) => format!("Extension '{name}' is not installed in the server-wide store"),
    }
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

/// Whose place a write may change, as [`ServerExtensionStores::placement`]
/// decides it.
enum Placement {
    /// The server-wide store (and the server-wide plugin directory).
    ServerWide,
    /// The given tenant's own store (and its own plugin directory).
    Tenant(TenantId),
}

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

    /// Whose store a write by `caller` for `scope` may change: the one decision
    /// that [`Self::write_root`] and [`Self::plugin_stage_root`] project onto a
    /// directory, so the installed tree, its revocations and its staged UI
    /// plugins can never land in different tenants' places.
    fn placement(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
    ) -> Result<Placement, TenantStoreError> {
        match self.tenancy {
            // One tenant: the server-wide store is that tenant's store.
            ServerTenancy::SingleTenant => Ok(Placement::ServerWide),
            ServerTenancy::MultiTenant => match scope {
                // What every tenant launches is the operator's to change.
                StoreScope::ServerWide if caller.is_operator() => Ok(Placement::ServerWide),
                StoreScope::ServerWide => Err(TenantStoreError::ServerWideRequiresOperator {
                    tenant: caller.tenant().cloned(),
                }),
                StoreScope::OwnTenant => {
                    let tenant = caller.tenant().ok_or(TenantStoreError::TenantRequired)?;
                    match self.per_tenant {
                        PerTenantStore::Enabled => Ok(Placement::Tenant(tenant.clone())),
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

    /// The store root a write by `caller` for `scope` lands in: the directory an
    /// install materializes `<name>/` into, and whose `revocations.toml` a
    /// revocation edits. Refused when the write would reach a store the caller
    /// may not change.
    pub fn write_root(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
    ) -> Result<PathBuf, TenantStoreError> {
        Ok(self.store_root_of(&self.placement(caller, scope)?))
    }

    /// The store root of `placement`.
    fn store_root_of(&self, placement: &Placement) -> PathBuf {
        match placement {
            Placement::ServerWide => self.server_root.clone(),
            Placement::Tenant(tenant) => self.tenant_root(tenant),
        }
    }

    /// The directory, under the plugin host's `plugins_dir`, that `caller`'s UI
    /// plugins for `scope` are staged in: `plugins_dir` itself for the
    /// server-wide store, `<plugins_dir>/.tenants/<tenant id>` for a tenant's
    /// own store. Refused exactly when [`Self::write_root`] is, since a plugin
    /// is staged from the tree that write installed.
    pub fn plugin_stage_root(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
        plugins_dir: &Path,
    ) -> Result<PathBuf, TenantStoreError> {
        Ok(plugin_root_of(&self.placement(caller, scope)?, plugins_dir))
    }

    /// The plugin directories a plugin host serves to `tenant`'s sessions,
    /// highest priority first: the tenant's own staged plugins (multi-tenant,
    /// per-tenant store enabled), then the server-wide ones in `plugins_dir`.
    /// A plugin id staged in both is the tenant's own for that tenant, as a
    /// tenant's Extension shadows the server-wide one of its name
    /// ([`Self::launch_roots`]). No tenant is ever served another's.
    pub fn plugin_roots(&self, tenant: Option<&TenantId>, plugins_dir: &Path) -> Vec<PathBuf> {
        let mut roots = Vec::with_capacity(2);
        roots.extend(
            self.own_store_tenant(tenant)
                .map(|tenant| plugin_root_of(&Placement::Tenant(tenant.clone()), plugins_dir)),
        );
        roots.push(plugins_dir.to_path_buf());
        roots
    }

    /// Stage the UI plugins of the Extension `name`, as installed in the store
    /// `caller` may write for `scope`, where the plugin host finds them: each
    /// plugin's directory is copied to `<stage root>/<plugin id>`
    /// ([`Self::plugin_stage_root`]), replacing what that one directory held.
    /// Returns the staged directories by plugin id.
    ///
    /// The tree staged is the one in that same store, never another store's: a
    /// tenant stages its own copy of `name`, the operator the server-wide copy.
    /// Every plugin id must name one directory: a single portable path
    /// component that does not start with `.`, which keeps [`TENANTS_DIR`], `..`
    /// and hidden entries out of reach. One that does not refuses the whole
    /// call before anything is staged. Only regular files and directories are
    /// copied, and a plugin whose copy fails is removed rather than left half
    /// staged. Plugins that a previous revision of `name` staged and this one
    /// dropped are the caller's to remove ([`Self::unstage_ui_plugin`]).
    pub fn stage_ui_plugins(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
        name: &str,
        plugins_dir: &Path,
    ) -> Result<BTreeMap<String, PathBuf>, TenantWriteError> {
        let placement = self.placement(caller, scope)?;
        check_extension_name(name)?;
        let store_dir = DirExtensionStore::new(vec![self.store_root_of(&placement)])
            .extension_dir(name)
            .ok_or_else(|| TenantWriteError::NotInstalled {
                name: name.to_string(),
                tenant: match &placement {
                    Placement::Tenant(tenant) => Some(tenant.clone()),
                    Placement::ServerWide => None,
                },
                server_wide: matches!(placement, Placement::ServerWide),
            })?;
        let extension = crate::load_extension(&store_dir)
            .with_context(|| {
                format!(
                    "failed to load Extension '{name}' from {}",
                    store_dir.display()
                )
            })
            .map_err(TenantWriteError::Invalid)?;
        let plugins = extension.ui_plugin_ids();
        for plugin_id in plugins.values() {
            check_plugin_id(plugin_id)?;
        }
        let stage_root = plugin_root_of(&placement, plugins_dir);
        let mut staged = BTreeMap::new();
        for (path, plugin_id) in plugins {
            let dest = stage_root.join(plugin_id);
            replace_tree(&store_dir.join(path), &dest)
                .with_context(|| {
                    format!(
                        "failed to stage UI plugin '{plugin_id}' of '{name}' into {}",
                        dest.display()
                    )
                })
                .map_err(TenantWriteError::Store)?;
            staged.insert(plugin_id.clone(), dest);
        }
        Ok(staged)
    }

    /// Remove the UI plugin staged as `plugin_id` from the plugin directory
    /// `caller` may write for `scope` ([`Self::plugin_stage_root`]), and nothing
    /// else: no other tenant's plugin and, for a tenant, no server-wide one.
    /// Returns whether one was staged there. `plugin_id` is checked as
    /// [`Self::stage_ui_plugins`] checks it.
    pub fn unstage_ui_plugin(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
        plugins_dir: &Path,
        plugin_id: &str,
    ) -> Result<bool, TenantWriteError> {
        let stage_root = self.plugin_stage_root(caller, scope, plugins_dir)?;
        check_plugin_id(plugin_id)?;
        let dir = stage_root.join(plugin_id);
        remove_entry(&dir)
            .with_context(|| {
                format!(
                    "failed to unstage UI plugin '{plugin_id}' from {}",
                    dir.display()
                )
            })
            .map_err(TenantWriteError::Store)
    }

    /// Where `caller`'s enablement of an Extension for `scope` is written.
    ///
    /// Enabling is configuration, not a store write, so it follows its own
    /// rule. On a single-tenant server, and for the operator enabling an
    /// Extension for every tenant, it is the server's own configuration
    /// ([`EnablementTarget::ServerConfig`], [`crate::manage::add_extra`]). A
    /// tenant on a multi-tenant server enables in its own `extensions`
    /// configuration fragment ([`EnablementTarget::TenantFragment`],
    /// [`Self::enable_for_tenant`]), whether or not it has a store of its own:
    /// enabling an operator's Extension for one tenant changes nothing for the
    /// others, while a write to the server's configuration would enable it for
    /// all of them.
    pub fn enablement_target(
        &self,
        caller: &StoreCaller,
        scope: StoreScope,
    ) -> Result<EnablementTarget, TenantStoreError> {
        match (self.tenancy, scope) {
            (ServerTenancy::SingleTenant, _) => Ok(EnablementTarget::ServerConfig),
            (ServerTenancy::MultiTenant, StoreScope::ServerWide) if caller.is_operator() => {
                Ok(EnablementTarget::ServerConfig)
            }
            (ServerTenancy::MultiTenant, StoreScope::ServerWide) => {
                Err(TenantStoreError::ServerWideRequiresOperator {
                    tenant: caller.tenant().cloned(),
                })
            }
            (ServerTenancy::MultiTenant, StoreScope::OwnTenant) => caller
                .tenant()
                .cloned()
                .map(EnablementTarget::TenantFragment)
                .ok_or(TenantStoreError::TenantRequired),
        }
    }

    /// Enable the Extension `name` for the tenant `caller` acts for, in that
    /// tenant's own `extensions` configuration fragment.
    ///
    /// `name` is resolved the way the tenant's launches resolve it
    /// ([`Self::launch_store`]): the tenant's own store first, then the
    /// server-wide store. The Extension found there is loaded and checked
    /// against this host before anything is written, and the result says which
    /// copy was found and whether it is privileged. Then
    /// `extensions.<name>.enabled = true` is committed to `fragment`, the
    /// caller's tenant's fragment ([`crate::fragment`]), by compare-and-swap,
    /// retried a few times when a concurrent write moved it. The server's own
    /// configuration is never read or written, so no other tenant's enabled set
    /// changes.
    ///
    /// Refused with [`TenantStoreError::TenantRequired`] for a caller that acts
    /// for no tenant. Which fragment to pass is the server's to get right: the
    /// one its sessions for `caller`'s tenant merge.
    pub fn enable_for_tenant(
        &self,
        caller: &StoreCaller,
        name: &str,
        fragment: &dyn FragmentStore,
    ) -> Result<TenantEnablement, TenantWriteError> {
        let tenant = caller.tenant().ok_or(TenantStoreError::TenantRequired)?;
        check_extension_name(name)?;
        let store_dir = self.launch_store(Some(tenant)).extension_dir(name).ok_or_else(|| {
            TenantWriteError::NotInstalled {
                name: name.to_string(),
                tenant: self.own_store_tenant(Some(tenant)).cloned(),
                server_wide: true,
            }
        })?;
        let extension = crate::load_extension(&store_dir)
            .with_context(|| {
                format!(
                    "failed to load Extension '{name}' from {}",
                    store_dir.display()
                )
            })
            .and_then(|extension| {
                crate::manage::validate_host_compatibility(&extension)?;
                Ok(extension)
            })
            .map_err(TenantWriteError::Invalid)?;
        let generation = edit_fragment(fragment, name, |document, _| {
            crate::fragment::per_extra_entry(document, name)
                .insert("enabled".to_string(), serde_json::Value::Bool(true));
        })?;
        Ok(TenantEnablement {
            tenant: tenant.clone(),
            store_dir,
            privileged: extension.is_privileged(),
            generation,
        })
    }

    /// Withdraw the tenant's own enablement of `name`: remove
    /// `extensions.<name>.enabled` (and its pin, if any) from `fragment`, the
    /// tenant's `extensions` configuration fragment, by compare-and-swap.
    /// Returns whether the fragment carried an enablement for `name`. Like
    /// [`Self::enable_for_tenant`], it never touches the server's configuration
    /// or another tenant's fragment, and it needs no installed copy of `name`.
    pub fn disable_for_tenant(
        &self,
        caller: &StoreCaller,
        name: &str,
        fragment: &dyn FragmentStore,
    ) -> Result<bool, TenantWriteError> {
        caller.tenant().ok_or(TenantStoreError::TenantRequired)?;
        check_extension_name(name)?;
        let mut had = false;
        edit_fragment(fragment, name, |document, enforced| {
            had = crate::fragment::has_enabled_key(document, name);
            crate::fragment::remove_enabled(document, enforced, name);
        })?;
        Ok(had)
    }

    /// The tenant whose own store, and own staged plugins, a launch for
    /// `tenant` reads before the server-wide ones: only a multi-tenant server
    /// with the per-tenant store enabled keeps them.
    fn own_store_tenant<'t>(&self, tenant: Option<&'t TenantId>) -> Option<&'t TenantId> {
        match (self.tenancy, self.per_tenant) {
            (ServerTenancy::MultiTenant, PerTenantStore::Enabled) => tenant,
            _ => None,
        }
    }

    /// The tenant store a launch for `tenant` reads before the server-wide one.
    fn tenant_launch_root(&self, tenant: Option<&TenantId>) -> Option<PathBuf> {
        self.own_store_tenant(tenant).map(|tenant| self.tenant_root(tenant))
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

/// Refuse a name that cannot be an Extension's: one that no store lookup
/// resolves ([`crate::store::DirExtensionStore`]), or one of the `[extensions]`
/// section's own keys (`default`, `trust`), whose `extensions.<name>` entry is
/// not an Extension's.
fn check_extension_name(name: &str) -> Result<(), TenantWriteError> {
    if crate::store::is_store_name(name)
        && !ah_config_types::extensions::is_reserved_extension_name(name)
    {
        Ok(())
    } else {
        Err(TenantWriteError::Invalid(anyhow::anyhow!(
            "'{name}' cannot name an Extension"
        )))
    }
}

/// The directory UI plugins of `placement`'s store are staged in, under the
/// plugin host's `plugins_dir`: `plugins_dir` itself for the server-wide store,
/// `<plugins_dir>/.tenants/<tenant id>` for a tenant's own store.
///
/// The host discovers a plugin as `<plugins_dir>/<entry>/ah-plugin.json`, so it
/// never mistakes [`TENANTS_DIR`] for a plugin, and no plugin id can name it
/// ([`check_plugin_id`]).
fn plugin_root_of(placement: &Placement, plugins_dir: &Path) -> PathBuf {
    match placement {
        Placement::ServerWide => plugins_dir.to_path_buf(),
        Placement::Tenant(tenant) => plugins_dir.join(TENANTS_DIR).join(tenant.as_str()),
    }
}

/// Refuse a UI plugin id (`ah-plugin.json`'s `id`) that cannot name exactly one
/// directory in a plugin stage root: anything but a single portable path
/// component ([`crate::payload::validate_component`]), or one starting with `.`,
/// which would reach [`TENANTS_DIR`], `.`, `..` or a hidden entry.
fn check_plugin_id(plugin_id: &str) -> Result<(), TenantWriteError> {
    let checked = if plugin_id.starts_with('.') {
        Err(anyhow::anyhow!("it starts with '.'"))
    } else {
        crate::payload::validate_component(plugin_id)
    };
    checked
        .with_context(|| format!("UI plugin id '{plugin_id}' cannot name a plugin directory"))
        .map_err(TenantWriteError::Invalid)
}

/// Copy the directory `src` to `dest`, replacing what `dest` held. A copy that
/// fails removes what it wrote, so no plugin is left half staged.
fn replace_tree(src: &Path, dest: &Path) -> anyhow::Result<()> {
    remove_entry(dest)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    copy_plain_tree(src, dest).inspect_err(|_| {
        // Best effort: the copy's own error is the one to report.
        let _ = remove_entry(dest);
    })
}

/// Copy the directory `src` to the new directory `dest`, refusing anything that
/// is neither a regular file nor a directory. Unlike the CLI's copy of a local
/// source ([`crate::manage`]), it never follows a symbolic link, so a stage
/// reads nothing outside the installed tree.
fn copy_plain_tree(src: &Path, dest: &Path) -> anyhow::Result<()> {
    let metadata = std::fs::symlink_metadata(src)
        .with_context(|| format!("failed to read {}", src.display()))?;
    anyhow::ensure!(metadata.is_dir(), "{} is not a directory", src.display());
    std::fs::create_dir(dest).with_context(|| format!("failed to create {}", dest.display()))?;
    for entry in
        std::fs::read_dir(src).with_context(|| format!("failed to read {}", src.display()))?
    {
        let entry = entry.with_context(|| format!("failed to read {}", src.display()))?;
        let (from, to) = (entry.path(), dest.join(entry.file_name()));
        let kind = entry
            .file_type()
            .with_context(|| format!("failed to read {}", from.display()))?;
        if kind.is_dir() {
            copy_plain_tree(&from, &to)?;
        } else if kind.is_file() {
            std::fs::copy(&from, &to).with_context(|| {
                format!("failed to copy {} to {}", from.display(), to.display())
            })?;
        } else {
            anyhow::bail!(
                "{} is neither a regular file nor a directory",
                from.display()
            );
        }
    }
    Ok(())
}

/// Remove `path`, whether a directory tree, a file or a symbolic link (never
/// its target). Returns whether there was anything to remove.
fn remove_entry(path: &Path) -> anyhow::Result<bool> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    if metadata.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
    .with_context(|| format!("failed to remove {}", path.display()))?;
    Ok(true)
}

/// How many times a tenant fragment edit re-reads and re-applies itself when a
/// concurrent write moved the fragment between its read and its commit. Each
/// edit here is idempotent, so a retry is safe; the bound keeps a busy fragment
/// from spinning forever and then fails closed with the conflict.
const FRAGMENT_EDIT_ATTEMPTS: u32 = 4;

/// Apply `edit` to the `extensions` fragment in `fragment` by compare-and-swap
/// ([`FragmentStore::commit`]) and return the generation it leaves. An edit that
/// changes nothing commits nothing.
///
/// The stored document is checked first: a fragment whose `extensions` table,
/// or whose entry for `name`, is not an object is reported rather than edited,
/// so corrupt configuration fails the write instead of the server.
fn edit_fragment(
    fragment: &dyn FragmentStore,
    name: &str,
    mut edit: impl FnMut(&mut serde_json::Value, &mut Vec<String>),
) -> Result<FragmentGeneration, TenantWriteError> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let loaded = fragment.load().map_err(TenantWriteError::Fragment)?;
        let document = &loaded.fragment.document;
        let extensions = document.get("extensions");
        let entry = extensions.and_then(|extensions| extensions.get(name));
        if !document.is_object()
            || extensions.is_some_and(|value| !value.is_object())
            || entry.is_some_and(|value| !value.is_object())
        {
            return Err(TenantWriteError::Fragment(InstallError::Fragment(format!(
                "the stored fragment's `extensions.{name}` is not a table; refusing to edit it"
            ))));
        }
        let mut next = loaded.fragment.clone();
        edit(&mut next.document, &mut next.enforced);
        if next == loaded.fragment {
            return Ok(loaded.generation);
        }
        match fragment.commit(loaded.generation, &next) {
            Ok(()) => return Ok(loaded.generation.next()),
            Err(InstallError::FragmentConflict { .. }) if attempt < FRAGMENT_EDIT_ATTEMPTS => {}
            Err(error) => return Err(TenantWriteError::Fragment(error)),
        }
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
    fn a_tenant_enables_in_its_own_fragment_and_only_the_operator_in_the_servers_config() {
        let acme = StoreCaller::tenant_admin(tenant("acme"));
        let operator = StoreCaller::operator();
        // One tenant: the server's configuration is that tenant's configuration.
        let single = ServerExtensionStores::new("/srv/ext", ServerTenancy::SingleTenant);
        for caller in [&acme, &operator] {
            for scope in [StoreScope::OwnTenant, StoreScope::ServerWide] {
                assert_eq!(
                    single.enablement_target(caller, scope),
                    Ok(EnablementTarget::ServerConfig),
                    "{caller:?} {scope:?}"
                );
            }
        }
        // Several tenants: a tenant enables in its own fragment whether or not
        // it has a store of its own, and only the operator in the server's.
        for per_tenant in [PerTenantStore::Disabled, PerTenantStore::Enabled] {
            let multi = ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant)
                .with_per_tenant_store(per_tenant);
            assert_eq!(
                multi.enablement_target(&acme, StoreScope::OwnTenant),
                Ok(EnablementTarget::TenantFragment(tenant("acme"))),
                "{per_tenant:?}"
            );
            assert_eq!(
                multi.enablement_target(&acme, StoreScope::ServerWide),
                Err(TenantStoreError::ServerWideRequiresOperator {
                    tenant: Some(tenant("acme"))
                })
            );
            assert_eq!(
                multi.enablement_target(&operator, StoreScope::ServerWide),
                Ok(EnablementTarget::ServerConfig)
            );
            assert_eq!(
                multi.enablement_target(&operator, StoreScope::OwnTenant),
                Err(TenantStoreError::TenantRequired)
            );
            assert_eq!(
                multi.enablement_target(&StoreCaller::new(None, false), StoreScope::ServerWide),
                Err(TenantStoreError::ServerWideRequiresOperator { tenant: None })
            );
        }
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

    #[test]
    fn a_tenant_ui_plugin_is_staged_in_its_own_plugin_directory() {
        let plugins = Path::new("/srv/plugins");
        let acme = StoreCaller::tenant_admin(tenant("acme"));
        let operator = StoreCaller::operator();
        // One tenant: the host's plugins directory is that tenant's.
        let single = ServerExtensionStores::new("/srv/ext", ServerTenancy::SingleTenant);
        for caller in [&acme, &operator] {
            for scope in [StoreScope::OwnTenant, StoreScope::ServerWide] {
                assert_eq!(
                    single.plugin_stage_root(caller, scope, plugins),
                    Ok(plugins.to_path_buf()),
                    "{caller:?} {scope:?}"
                );
            }
        }
        assert_eq!(
            single.plugin_roots(Some(&tenant("acme")), plugins),
            [plugins]
        );

        // Several tenants with a store each: a tenant stages in its own
        // directory, and only the operator in the server-wide one.
        let multi = ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant)
            .with_per_tenant_store(PerTenantStore::Enabled);
        let acme_plugins = PathBuf::from("/srv/plugins/.tenants/acme");
        assert_eq!(
            multi.plugin_stage_root(&acme, StoreScope::OwnTenant, plugins),
            Ok(acme_plugins.clone())
        );
        assert_eq!(
            multi.plugin_stage_root(&acme, StoreScope::ServerWide, plugins),
            Err(TenantStoreError::ServerWideRequiresOperator {
                tenant: Some(tenant("acme"))
            })
        );
        assert_eq!(
            multi.plugin_stage_root(&operator, StoreScope::ServerWide, plugins),
            Ok(plugins.to_path_buf())
        );
        assert_eq!(
            multi.plugin_stage_root(&operator, StoreScope::OwnTenant, plugins),
            Err(TenantStoreError::TenantRequired)
        );
        assert_eq!(
            multi.plugin_roots(Some(&tenant("acme")), plugins),
            [acme_plugins, plugins.to_path_buf()]
        );
        assert_eq!(multi.plugin_roots(None, plugins), [plugins]);

        // Several tenants sharing one store: no tenant stages anything.
        let shared = ServerExtensionStores::new("/srv/ext", ServerTenancy::MultiTenant);
        assert_eq!(
            shared.plugin_stage_root(&acme, StoreScope::OwnTenant, plugins),
            Err(TenantStoreError::PerTenantStoreRequired {
                tenant: tenant("acme")
            })
        );
        assert_eq!(
            shared.plugin_roots(Some(&tenant("acme")), plugins),
            [plugins]
        );
    }

    #[test]
    fn a_tenant_ui_plugin_id_names_exactly_one_directory() {
        for id in ["notes-ui", "com.example.notes", "Notes_UI 2", "a"] {
            assert!(check_plugin_id(id).is_ok(), "{id:?}");
        }
        for id in [
            "",
            ".",
            "..",
            TENANTS_DIR,
            ".hidden",
            "../acme",
            "a/b",
            "a\\b",
            "C:",
            "notes.",
            " notes",
            "NUL",
            "caf\u{e9}",
        ] {
            assert!(
                matches!(check_plugin_id(id), Err(TenantWriteError::Invalid(_))),
                "{id:?}"
            );
        }
    }
}
