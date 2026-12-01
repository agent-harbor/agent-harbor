// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Installing an Extension on the server: the one install path
//! (`specs/Plugin-Framework.md` § "Packaging: Plugins and Extensions";
//! `specs/Extensions.md` § "Capability-bearing parts and grants").
//!
//! An Extension is fetched from a signed registry and verified, then installed
//! through the EX18 transaction ([`ah_extensions::install_verified_extension`]),
//! which records `extensions.<name>.installed`, `.parts` and `.grants` in the
//! installing organization's **owner grants record**
//! ([`ah_local_db::ExtensionOwnerGrantsStore`]). The org's `extensions`
//! configuration fragment is the administrator ceiling over it.
//!
//! Each `[[ui_plugins]]` part is then staged into the plugin host's directory
//! under its `ah-plugin.json` id and the host is reloaded, so the plugin runs.
//! The install record keeps each staged plugin's id with its part, which is the
//! link from a running plugin to its installed Extension
//! ([`ah_extensions::ui_plugin_link`]).
//!
//! The standalone `ah-extra.json` envelope this replaces is retired.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_extensions::capability::{CapabilityAccess, CapabilityEnvelope};
use ah_extensions::update_policy::{
    CheckStatus, HardCheck, PartKey, ReleaseRelation, UpdatePolicy,
};
use ah_extensions::{
    FragmentDocument, FragmentGeneration, FragmentStore, InstallError, InstallOutcome,
    InstallRequest, LoadedFragment, PartGrant, PartGrantState, Registry, RepositoryNarrowing,
    RuntimeSupport, TrustedGrants, TrustedScope, UiPluginLink, VerifiedArtifact,
};
use ah_local_db::{ConfigFragmentsStore, Database, ExtensionOwnerGrantsStore, FragmentScope};
use config_core::Scope;
use serde_json::Value as J;
use tracing::{info, warn};

use crate::plugin_host_supervisor::PluginHostSupervisor;

/// The name of the organization's `extensions` configuration fragment, its
/// administrator ceiling.
const EXTENSIONS_FRAGMENT: &str = "extensions";

/// Why a server install, plan or removal failed.
#[derive(Debug, thiserror::Error)]
pub enum ExtensionInstallError {
    /// The request named something that cannot be installed as asked.
    #[error("{0}")]
    Invalid(String),
    /// The registry refused to hand over a verified artifact.
    #[error("{0}")]
    Verification(String),
    /// The EX18 transaction refused.
    #[error(transparent)]
    Install(#[from] InstallError),
    /// Another installed Extension already runs a plugin under this id.
    #[error(
        "ui_plugin '{part_id}' of '{extension}' has ah-plugin.json id '{plugin_id}', which \
         '{other}' already installed; the plugin host runs one plugin per id"
    )]
    PluginIdTaken {
        extension: String,
        part_id: String,
        plugin_id: String,
        other: String,
    },
    /// The database failed.
    #[error("database: {0}")]
    Database(String),
    /// Staging a plugin into the host's directory failed.
    #[error("failed to stage ui_plugin '{plugin_id}' into {path}: {source}")]
    Stage {
        plugin_id: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl From<ah_local_db::Error> for ExtensionInstallError {
    fn from(error: ah_local_db::Error) -> Self {
        Self::Database(error.to_string())
    }
}

/// One capability-bearing part of an Extension and what it requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedPart {
    /// The part's identity within the Extension.
    pub part: PartKey,
    /// For a `ui_plugin` part, its `ah-plugin.json` id.
    pub plugin_id: Option<String>,
    /// Everything the part requests.
    pub requested: BTreeSet<CapabilityAccess>,
    /// The requests the part cannot load without.
    pub required: BTreeSet<CapabilityAccess>,
}

/// What installing an Extension would ask for.
#[derive(Debug, Clone)]
pub struct InstallPlan {
    /// The Extension's name.
    pub extension: String,
    /// The version that would install.
    pub version: String,
    /// Its revision (content hash), which every approval binds to.
    pub revision: String,
    /// The account that signed it.
    pub publisher: Option<String>,
    /// Each capability-bearing part.
    pub parts: Vec<PlannedPart>,
}

/// One part's approval, as the install request states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartApproval {
    /// The part approved.
    pub part: PartKey,
    /// The accesses approved; anything requested and not listed is denied.
    pub approved: BTreeSet<CapabilityAccess>,
}

/// What an install did.
#[derive(Debug, Clone)]
pub struct InstalledExtension {
    /// The committed EX18 outcome.
    pub outcome: InstallOutcome,
    /// The plugin directories staged into the plugin host, by plugin id.
    pub staged: BTreeMap<String, PathBuf>,
}

/// Where the plugin host discovers plugins, when the server runs one.
pub fn host_plugins_dir() -> Option<PathBuf> {
    std::env::var_os("AH_PLUGIN_HOST_PLUGINS_DIR").map(PathBuf::from)
}

/// The organization's owner grants record as the install transaction's
/// [`FragmentStore`]. The transaction is synchronous, so it runs on a blocking
/// thread and each call here blocks on the database through `runtime`.
pub struct OrgOwnerRecord {
    db: Arc<Database>,
    org: String,
    updated_by: Option<String>,
    runtime: tokio::runtime::Handle,
}

impl OrgOwnerRecord {
    /// The record of `org`, written as `updated_by`.
    pub fn new(
        db: Arc<Database>,
        org: impl Into<String>,
        updated_by: Option<String>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            db,
            org: org.into(),
            updated_by,
            runtime,
        }
    }
}

impl FragmentStore for OrgOwnerRecord {
    fn load(&self) -> Result<LoadedFragment, InstallError> {
        let record = self
            .runtime
            .block_on(ExtensionOwnerGrantsStore::for_database(&self.db).load(&self.org))
            .map_err(|error| InstallError::Fragment(error.to_string()))?;
        Ok(match record {
            None => LoadedFragment {
                generation: FragmentGeneration::INITIAL,
                fragment: FragmentDocument::default(),
            },
            Some(record) => LoadedFragment {
                generation: FragmentGeneration::from_raw(record.generation),
                fragment: FragmentDocument {
                    document: record.document,
                    enforced: record.enforced,
                },
            },
        })
    }

    fn commit(
        &self,
        expected: FragmentGeneration,
        next: &FragmentDocument,
    ) -> Result<(), InstallError> {
        let store = ExtensionOwnerGrantsStore::for_database(&self.db);
        let committed = self
            .runtime
            .block_on(store.commit(
                &self.org,
                expected.get(),
                &next.document,
                &next.enforced,
                self.updated_by.as_deref(),
            ))
            .map_err(|error| InstallError::Fragment(error.to_string()))?;
        if committed {
            return Ok(());
        }
        let found = self
            .runtime
            .block_on(store.load(&self.org))
            .map_err(|error| InstallError::Fragment(error.to_string()))?
            .map_or(FragmentGeneration::INITIAL, |record| {
                FragmentGeneration::from_raw(record.generation)
            });
        Err(InstallError::FragmentConflict { expected, found })
    }
}

/// The organization's owner grants record document (`{"extensions": {}}`
/// when it has none).
pub async fn owner_document(db: &Database, org: &str) -> Result<J, ExtensionInstallError> {
    Ok(
        ExtensionOwnerGrantsStore::for_database(db).load(org).await?.map_or_else(
            || FragmentDocument::default().document,
            |record| record.document,
        ),
    )
}

/// The organization's administrator ceiling: its `extensions` configuration
/// fragment at the org scope.
pub async fn admin_document(db: &Database, org: &str) -> Result<J, ExtensionInstallError> {
    Ok(ConfigFragmentsStore::for_database(db)
        .get_fragment(org, FragmentScope::Org, "", EXTENSIONS_FRAGMENT)
        .await?
        .map_or_else(
            || FragmentDocument::default().document,
            |fragment| fragment.document,
        ))
}

/// The installed Extension the plugin `plugin_id` belongs to in `org`, if the
/// organization installed one that names it.
pub async fn link_of(
    db: &Database,
    org: &str,
    plugin_id: &str,
) -> Result<Option<UiPluginLink>, ExtensionInstallError> {
    Ok(ah_extensions::ui_plugin_link(
        &owner_document(db, org).await?,
        plugin_id,
    ))
}

fn parse_spec(spec: &str) -> Result<ah_extensions::ExtensionRef, ExtensionInstallError> {
    spec.parse::<ah_extensions::ExtensionRef>().map_err(|error| {
        ExtensionInstallError::Invalid(format!("invalid Extension reference '{spec}': {error}"))
    })
}

/// Fetch `spec` (`name[@version]`) from the registry at `registry_root` and
/// verify it. Runs on a blocking thread: verification reads the whole artifact.
async fn verify(
    registry_root: &Path,
    spec: &str,
) -> Result<VerifiedArtifact, ExtensionInstallError> {
    let reference = parse_spec(spec)?;
    let root = registry_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let registry = Registry::new(&root);
        let version = registry
            .resolve_version(&reference.name, reference.version.as_deref())
            .map_err(|error| ExtensionInstallError::Verification(format!("{error:#}")))?;
        registry.verify(&reference.name, &version).map_err(|error| {
            ExtensionInstallError::Verification(format!(
                "failed to verify '{}@{version}' from {}: {error:#}",
                reference.name,
                root.display()
            ))
        })
    })
    .await
    .map_err(|error| ExtensionInstallError::Invalid(format!("verification task failed: {error}")))?
}

fn envelopes(
    artifact: &VerifiedArtifact,
) -> Result<BTreeMap<PartKey, CapabilityEnvelope>, ExtensionInstallError> {
    let mut parts = BTreeMap::new();
    for envelope in artifact
        .part_envelopes()
        .map_err(|error| ExtensionInstallError::Invalid(format!("{error:#}")))?
    {
        let subject = envelope.subject();
        parts.insert(
            PartKey {
                part_type: subject.part_type(),
                part_id: subject.part_id().to_string(),
            },
            envelope,
        );
    }
    Ok(parts)
}

fn plan_of(artifact: &VerifiedArtifact) -> Result<InstallPlan, ExtensionInstallError> {
    let ids = artifact.ui_plugin_ids();
    let parts = envelopes(artifact)?
        .into_iter()
        .map(|(part, envelope)| PlannedPart {
            plugin_id: (part.part_type == ah_extensions::capability::PartType::UiPlugin)
                .then(|| ids.get(&part.part_id).cloned())
                .flatten(),
            requested: envelope.requested().clone(),
            required: envelope.required().clone(),
            part,
        })
        .collect();
    Ok(InstallPlan {
        extension: artifact.identity().name.clone(),
        version: artifact.identity().version.clone(),
        revision: artifact.revision().to_string(),
        publisher: artifact.authenticated_publisher_id().map(str::to_string),
        parts,
    })
}

/// What installing `spec` from `registry_root` would request, part by part,
/// without installing anything.
pub async fn plan(registry_root: &Path, spec: &str) -> Result<InstallPlan, ExtensionInstallError> {
    plan_of(&verify(registry_root, spec).await?)
}

/// The plugin host confines what a UI plugin does (the core brokers each of
/// its capabilities), so the server supports every request of a `ui_plugin`
/// part. Every other part runs elsewhere, on an agent's machine, under that
/// machine's own install and approvals; on the server it is unsupported.
fn server_runtime_support(parts: &BTreeMap<PartKey, CapabilityEnvelope>) -> RuntimeSupport {
    parts
        .iter()
        .filter(|(part, _)| part.part_type == ah_extensions::capability::PartType::UiPlugin)
        .fold(RuntimeSupport::none(), |support, (_, envelope)| {
            support.declare_supporting_all_of(envelope)
        })
}

/// The fresh activation checks the server can establish for `artifact`.
///
/// The registry verified the signature and the content and refused a revoked
/// version before handing the artifact over. A version installed before with
/// other bytes fails the immutable-version check. Each UI plugin's
/// `ah-plugin.json` is checked against the host's protocol contract. The open
/// marketplace sells nothing, so no entitlement is needed; the administrator's
/// ceiling is applied part by part by the transaction itself, and a part the
/// server cannot confine is recorded unsupported rather than refusing the
/// install.
fn activation_checks(
    artifact: &VerifiedArtifact,
    owner: &J,
    store_dir: &Path,
) -> BTreeMap<HardCheck, CheckStatus> {
    let name = &artifact.identity().name;
    let installed = owner
        .get("extensions")
        .and_then(|e| e.get(name))
        .and_then(|e| e.get("installed"));
    let reused_version = installed.is_some_and(|record| {
        record.get("version").and_then(J::as_str) == Some(artifact.identity().version.as_str())
            && record.get("revision").and_then(J::as_str) != Some(artifact.revision())
    });
    let protocol = artifact.ui_plugin_ids().keys().all(|path| {
        plugin_manifest(store_dir, path).is_some_and(|manifest| {
            ah_plugin_protocol::marketplace::plan_install(
                &ah_plugin_protocol::marketplace::HostContract::v1(),
                &manifest,
            )
            .is_ok()
        })
    });
    let status = |passed: bool| {
        if passed {
            CheckStatus::Passed
        } else {
            CheckStatus::Blocked
        }
    };
    BTreeMap::from([
        (HardCheck::SignatureAndContent, CheckStatus::Passed),
        (HardCheck::ImmutableVersion, status(!reused_version)),
        (HardCheck::Revocation, CheckStatus::Passed),
        (HardCheck::Entitlement, CheckStatus::Passed),
        (HardCheck::AdministratorCeiling, CheckStatus::Passed),
        (HardCheck::Protocol, status(protocol)),
        (HardCheck::Platform, CheckStatus::Passed),
        (HardCheck::RuntimeConfinement, CheckStatus::Passed),
    ])
}

fn plugin_manifest(root: &Path, path: &str) -> Option<J> {
    let text = std::fs::read_to_string(root.join(path).join("ah-plugin.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// A plugin id another Extension of any organization already installed.
async fn taken_plugin_ids(
    db: &Database,
    extension: &str,
) -> Result<BTreeMap<String, String>, ExtensionInstallError> {
    let store = ExtensionOwnerGrantsStore::for_database(db);
    let mut taken = BTreeMap::new();
    for org in store.org_ids().await? {
        let Some(record) = store.load(&org).await? else {
            continue;
        };
        let Some(extensions) = record.document.get("extensions").and_then(J::as_object) else {
            continue;
        };
        for (other, entry) in extensions {
            if other == extension {
                continue;
            }
            let plugins = entry
                .get("installed")
                .and_then(|installed| installed.get(ah_extensions::UI_PLUGINS_KEY))
                .and_then(J::as_object);
            for plugin_id in plugins.into_iter().flatten().map(|(id, _)| id) {
                taken.insert(plugin_id.clone(), other.clone());
            }
        }
    }
    Ok(taken)
}

/// Whether any organization still has `extension` installed.
async fn installed_anywhere(db: &Database, extension: &str) -> Result<bool, ExtensionInstallError> {
    let store = ExtensionOwnerGrantsStore::for_database(db);
    for org in store.org_ids().await? {
        if let Some(record) = store.load(&org).await? {
            if record
                .document
                .get("extensions")
                .and_then(|e| e.get(extension))
                .and_then(|e| e.get("installed"))
                .is_some()
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Everything one server install needs.
pub struct ServerInstall<'a> {
    /// The database holding the owner grants records and the org fragments.
    pub db: Arc<Database>,
    /// The installing organization.
    pub org: &'a str,
    /// The principal installing, recorded on the owner grants record.
    pub installed_by: Option<String>,
    /// The signed registry to install from.
    pub registry_root: &'a Path,
    /// `name[@version]`.
    pub spec: &'a str,
    /// The owner's approval of each part; a part not listed is denied.
    pub approvals: Vec<PartApproval>,
    /// The organization's package update policy for the Extension, when the
    /// install states one.
    pub update_policy: Option<UpdatePolicy>,
    /// The installed store (`$AH_HOME/extensions` in production).
    pub store_root: PathBuf,
    /// The plugin host's plugin directory, when the server runs a host.
    pub plugins_dir: Option<PathBuf>,
    /// The running host to reload after staging.
    pub supervisor: Option<Arc<PluginHostSupervisor>>,
}

/// Install an Extension for one organization: verify it, run the EX18
/// transaction against the org's owner grants record with the org's
/// `extensions` fragment as the ceiling, then stage each UI plugin into the
/// plugin host under its manifest id and reload the host.
pub async fn install(
    request: ServerInstall<'_>,
) -> Result<InstalledExtension, ExtensionInstallError> {
    let artifact = verify(request.registry_root, request.spec).await?;
    let name = artifact.identity().name.clone();
    // A legacy artifact names a registry-selected label, not an account, so
    // nothing can be approved for it (EX18c); refuse it before reading its
    // requests.
    if artifact.authenticated_publisher_id().is_none() {
        return Err(InstallError::UnauthenticatedPublisher(name).into());
    }
    let parts = envelopes(&artifact)?;

    // A plugin id is the host's unit: two Extensions cannot both run one.
    let taken = taken_plugin_ids(&request.db, &name).await?;
    for (part_id, plugin_id) in artifact.ui_plugin_ids() {
        if let Some(other) = taken.get(plugin_id) {
            return Err(ExtensionInstallError::PluginIdTaken {
                extension: name,
                part_id: part_id.clone(),
                plugin_id: plugin_id.clone(),
                other: other.clone(),
            });
        }
    }

    let revision = artifact.revision().to_string();
    let mut owner = TrustedGrants::empty(TrustedScope::org_owner_record());
    if let Some(policy) = request.update_policy {
        owner = owner.with_package_policy(policy);
    }
    for approval in &request.approvals {
        let envelope = parts.get(&approval.part).ok_or_else(|| {
            ExtensionInstallError::Invalid(format!(
                "'{name}' has no {:?} part '{}' to approve",
                approval.part.part_type, approval.part.part_id
            ))
        })?;
        owner = owner.with_grant(
            PartGrant::new(
                envelope.subject().clone(),
                &revision,
                approval.approved.iter().cloned(),
            )
            .map_err(InstallError::from)?,
        );
    }
    let admin_doc = admin_document(&request.db, request.org).await?;
    let admin = TrustedGrants::from_document(
        &admin_doc,
        &name,
        TrustedScope::of(Scope::DbOrg).map_err(InstallError::from)?,
    )
    .map_err(InstallError::from)?;
    let owner_doc = owner_document(&request.db, request.org).await?;
    let runtime = server_runtime_support(&parts);

    // The checks read the plugin manifests from the verified bytes, so the
    // artifact is materialized once into a scratch directory for them.
    let scratch = tempfile::tempdir().map_err(|source| ExtensionInstallError::Stage {
        plugin_id: String::new(),
        path: std::env::temp_dir(),
        source,
    })?;
    artifact
        .materialize(scratch.path())
        .map_err(|error| ExtensionInstallError::Invalid(format!("{error:#}")))?;
    let checks = activation_checks(&artifact, &owner_doc, scratch.path());

    let store = OrgOwnerRecord::new(
        request.db.clone(),
        request.org,
        request.installed_by.clone(),
        tokio::runtime::Handle::current(),
    );
    let store_root = request.store_root.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let repository = RepositoryNarrowing::unrestricted();
        ah_extensions::install_verified_extension(InstallRequest {
            artifact: &artifact,
            store_root: &store_root,
            fragment: &store,
            owner: &owner,
            admin: &admin,
            repository: &repository,
            runtime: &runtime,
            checks: &checks,
        })
        .map(|outcome| (outcome, artifact))
    })
    .await
    .map_err(|error| ExtensionInstallError::Invalid(format!("install task failed: {error}")))?;
    let (outcome, artifact) = outcome?;

    let staged = activate(
        &outcome,
        &artifact,
        &owner_doc,
        request.plugins_dir.as_deref(),
        request.supervisor.as_ref(),
    )
    .await?;
    let blocked: Vec<_> = outcome
        .parts
        .iter()
        .filter(|part| part.state == PartGrantState::GrantBlocked)
        .map(|part| part.part.part_id.clone())
        .collect();
    if !blocked.is_empty() {
        info!(extension = %name, ?blocked, "installed Extension has grant-blocked parts");
    }
    Ok(InstalledExtension { outcome, staged })
}

/// Make an installed revision's UI plugins run: unstage the plugins the
/// previous revision (`previous_owner`'s record) had and this one dropped,
/// stage this one's under their manifest ids, and reload the host.
async fn activate(
    outcome: &InstallOutcome,
    artifact: &VerifiedArtifact,
    previous_owner: &J,
    plugins_dir: Option<&Path>,
    supervisor: Option<&Arc<PluginHostSupervisor>>,
) -> Result<BTreeMap<String, PathBuf>, ExtensionInstallError> {
    let Some(plugins_dir) = plugins_dir else {
        return Ok(BTreeMap::new());
    };
    let current: BTreeSet<&String> = artifact.ui_plugin_ids().values().collect();
    for dropped in previous_plugin_ids(previous_owner, &outcome.extra)
        .iter()
        .filter(|id| !current.contains(id))
    {
        let dir = plugins_dir.join(dropped);
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn!(%error, dir = %dir.display(), "failed to unstage a dropped plugin");
            }
        }
    }
    let staged = stage_ui_plugins(&outcome.store_dir, plugins_dir, artifact.ui_plugin_ids())?;
    if !staged.is_empty() {
        if let Some(supervisor) = supervisor {
            info!(extension = %outcome.extra, plugins = staged.len(), "installed Extension: reloading plugin host");
            supervisor.reload().await;
        }
    }
    Ok(staged)
}

/// How `candidate` orders against `installed`: dotted numeric versions are
/// compared segment by segment; anything else is not ordered, and no
/// automatic update proceeds over it.
fn release_relation(installed: &str, candidate: &str) -> ReleaseRelation {
    let parse = |version: &str| -> Option<Vec<u64>> {
        version.split('.').map(|segment| segment.parse::<u64>().ok()).collect()
    };
    match (parse(installed), parse(candidate)) {
        (Some(installed), Some(candidate)) => match candidate.cmp(&installed) {
            std::cmp::Ordering::Greater => ReleaseRelation::Upgrade,
            std::cmp::Ordering::Less => ReleaseRelation::Downgrade,
            std::cmp::Ordering::Equal => ReleaseRelation::Unknown,
        },
        _ => ReleaseRelation::Unknown,
    }
}

/// What an update did.
#[derive(Debug, Clone)]
pub enum UpdateOutcome {
    /// The candidate installed: its policies permitted it, and the approvals
    /// carried to it.
    Installed(InstalledExtension),
    /// The installed revision is the candidate already.
    Current,
    /// The candidate waits for an approval: an install of it through
    /// [`install`] with approvals. The explanation names what blocks it.
    Pending {
        /// The installed version.
        installed: String,
        /// The candidate version.
        candidate: String,
        /// Why it cannot install by itself.
        detail: String,
    },
}

/// Update an installed Extension to `spec` from the registry under its update
/// policies (`specs/Extensions.md` § Per-plugin update authorization, EX18).
/// A candidate the policies permit installs with the approvals carried to its
/// revision (under `auto-update-always`, everything it requests, within the
/// administrator's ceiling); one they do not stays pending until an install
/// with approvals approves it.
pub async fn update(request: ServerInstall<'_>) -> Result<UpdateOutcome, ExtensionInstallError> {
    let artifact = verify(request.registry_root, request.spec).await?;
    let name = artifact.identity().name.clone();
    let owner_doc = owner_document(&request.db, request.org).await?;
    let Some(installed) = installed_entry(&owner_doc, &name) else {
        return Err(ExtensionInstallError::Invalid(format!(
            "'{name}' is not installed; install it with approvals first"
        )));
    };
    let installed_version =
        installed.get("version").and_then(J::as_str).unwrap_or_default().to_string();
    let candidate_version = artifact.identity().version.clone();
    let owner = TrustedGrants::from_document(&owner_doc, &name, TrustedScope::org_owner_record())
        .map_err(InstallError::from)?;
    let admin_doc = admin_document(&request.db, request.org).await?;
    let admin = TrustedGrants::from_document(
        &admin_doc,
        &name,
        TrustedScope::of(Scope::DbOrg).map_err(InstallError::from)?,
    )
    .map_err(InstallError::from)?;
    let scratch = tempfile::tempdir().map_err(|source| ExtensionInstallError::Stage {
        plugin_id: String::new(),
        path: std::env::temp_dir(),
        source,
    })?;
    artifact
        .materialize(scratch.path())
        .map_err(|error| ExtensionInstallError::Invalid(format!("{error:#}")))?;
    let checks = activation_checks(&artifact, &owner_doc, scratch.path());
    let fragment = FragmentDocument {
        document: owner_doc.clone(),
        enforced: Vec::new(),
    };
    let plan = ah_extensions::plan_update(
        &fragment,
        &name,
        &artifact,
        &owner,
        &admin,
        release_relation(&installed_version, &candidate_version),
        &checks,
    )
    .map_err(|error| ExtensionInstallError::Invalid(error.to_string()))?;
    if plan.already_installed() {
        return Ok(UpdateOutcome::Current);
    }
    if !plan.permits_automatic_update() {
        return Ok(UpdateOutcome::Pending {
            installed: installed_version,
            candidate: candidate_version,
            detail: plan.explain(),
        });
    }

    // The approvals carried to the candidate's revision: what each part was
    // approved before, of what it requests now; everything it requests under
    // `auto-update-always`. The administrator's ceiling still applies.
    let parts = envelopes(&artifact)?;
    let revision = artifact.revision().to_string();
    let mut carried = TrustedGrants::empty(TrustedScope::org_owner_record());
    if let Some(policy) = owner.package_policy() {
        carried = carried.with_package_policy(policy);
    }
    for (part, policy) in owner.plugin_policies() {
        carried = carried.with_plugin_policy(part.clone(), *policy).map_err(InstallError::from)?;
    }
    for (part, envelope) in &parts {
        let policy = ah_extensions::grants::effective_update_policy(
            part.part_type.is_plugin().then_some(part),
            &owner,
            &admin,
        );
        let approved: BTreeSet<CapabilityAccess> = if policy == UpdatePolicy::AutoUpdateAlways {
            envelope.requested().clone()
        } else {
            owner
                .grants()
                .get(part)
                .map(|grant| {
                    grant
                        .approved()
                        .iter()
                        .filter(|access| envelope.requested().contains(*access))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        };
        if !approved.is_empty() {
            carried = carried.with_grant(
                PartGrant::new(envelope.subject().clone(), &revision, approved)
                    .map_err(InstallError::from)?,
            );
        }
    }
    let runtime = server_runtime_support(&parts);
    let store = OrgOwnerRecord::new(
        request.db.clone(),
        request.org,
        request.installed_by.clone(),
        tokio::runtime::Handle::current(),
    );
    let store_root = request.store_root.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let repository = RepositoryNarrowing::unrestricted();
        ah_extensions::apply_update(
            &plan,
            InstallRequest {
                artifact: &artifact,
                store_root: &store_root,
                fragment: &store,
                owner: &carried,
                admin: &admin,
                repository: &repository,
                runtime: &runtime,
                checks: &checks,
            },
        )
        .map(|outcome| (outcome, artifact))
    })
    .await
    .map_err(|error| ExtensionInstallError::Invalid(format!("update task failed: {error}")))?;
    let (outcome, artifact) =
        outcome.map_err(|error| ExtensionInstallError::Invalid(error.to_string()))?;
    let staged = activate(
        &outcome,
        &artifact,
        &owner_doc,
        request.plugins_dir.as_deref(),
        request.supervisor.as_ref(),
    )
    .await?;
    Ok(UpdateOutcome::Installed(InstalledExtension {
        outcome,
        staged,
    }))
}

/// The plugin ids `owner` records for `extension`'s installed revision.
fn previous_plugin_ids(owner: &J, extension: &str) -> Vec<String> {
    owner
        .get("extensions")
        .and_then(|e| e.get(extension))
        .and_then(|e| e.get("installed"))
        .and_then(|installed| installed.get(ah_extensions::UI_PLUGINS_KEY))
        .and_then(J::as_object)
        .map(|plugins| plugins.keys().cloned().collect())
        .unwrap_or_default()
}

/// Copy each UI plugin of the installed tree at `store_dir` into
/// `plugins_dir/<plugin id>`, replacing what was there.
fn stage_ui_plugins(
    store_dir: &Path,
    plugins_dir: &Path,
    plugins: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, PathBuf>, ExtensionInstallError> {
    let mut staged = BTreeMap::new();
    for (path, plugin_id) in plugins {
        let dest = plugins_dir.join(plugin_id);
        let stage = |source| ExtensionInstallError::Stage {
            plugin_id: plugin_id.clone(),
            path: dest.clone(),
            source,
        };
        if dest.exists() {
            std::fs::remove_dir_all(&dest).map_err(stage)?;
        }
        copy_tree(&store_dir.join(path), &dest).map_err(stage)?;
        staged.insert(plugin_id.clone(), dest);
    }
    Ok(staged)
}

/// Remove an Extension from one organization: its install record, approvals
/// and part states. When no organization has it installed any more, its
/// plugins are unstaged from the host and the host reloaded. Returns whether
/// the organization had it installed.
pub async fn uninstall(
    db: Arc<Database>,
    org: &str,
    removed_by: Option<String>,
    extension: &str,
    plugins_dir: Option<&Path>,
    supervisor: Option<Arc<PluginHostSupervisor>>,
) -> Result<bool, ExtensionInstallError> {
    let store = ExtensionOwnerGrantsStore::for_database(&db);
    let Some(record) = store.load(org).await? else {
        return Ok(false);
    };
    let plugin_ids = previous_plugin_ids(&record.document, extension);
    let mut document = record.document.clone();
    let mut enforced = record.enforced.clone();
    if !ah_extensions::forget_installed(&mut document, &mut enforced, extension) {
        return Ok(false);
    }
    if !store
        .commit(
            org,
            record.generation,
            &document,
            &enforced,
            removed_by.as_deref(),
        )
        .await?
    {
        return Err(InstallError::FragmentConflict {
            expected: FragmentGeneration::from_raw(record.generation),
            found: FragmentGeneration::from_raw(record.generation.saturating_add(1)),
        }
        .into());
    }
    if installed_anywhere(&db, extension).await? {
        return Ok(true);
    }
    if let Some(plugins_dir) = plugins_dir {
        let mut unstaged = false;
        for plugin_id in &plugin_ids {
            let dir = plugins_dir.join(plugin_id);
            if dir.exists() {
                if let Err(error) = std::fs::remove_dir_all(&dir) {
                    warn!(%error, dir = %dir.display(), "failed to unstage a removed Extension's plugin");
                } else {
                    unstaged = true;
                }
            }
        }
        if unstaged {
            if let Some(supervisor) = supervisor {
                info!(extension, "removed Extension: reloading plugin host");
                supervisor.reload().await;
            }
        }
    }
    Ok(true)
}

/// One part of an installed Extension, its requests and its grant.
#[derive(Debug, Clone)]
pub struct PartGrantView {
    /// The part, its requests and its plugin id.
    pub planned: PlannedPart,
    /// What the organization's owner approved for it.
    pub approved: BTreeSet<CapabilityAccess>,
    /// The recorded state: `granted`, `grant-blocked` or `not-selected`.
    pub state: Option<PartGrantState>,
    /// The recorded effective grant.
    pub effective: Vec<J>,
    /// The required requests the approvals leave out.
    pub missing_required: Vec<J>,
}

/// An installed Extension's grants in one organization.
#[derive(Debug, Clone)]
pub struct GrantsView {
    /// The Extension's name.
    pub extension: String,
    /// The installed version.
    pub version: String,
    /// The installed revision.
    pub revision: String,
    /// The account that signed it.
    pub publisher: String,
    /// Each capability-bearing part.
    pub parts: Vec<PartGrantView>,
}

/// A change to an installed Extension's approvals.
#[derive(Debug, Clone)]
pub enum ApprovalChange {
    /// Each listed part's approval becomes exactly its `approved` set:
    /// approving, narrowing, or (an empty set) denying it.
    Set(Vec<PartApproval>),
    /// One access leaves one part's approval.
    Revoke {
        /// The part.
        part: PartKey,
        /// The access revoked.
        access: CapabilityAccess,
    },
}

fn installed_entry<'a>(document: &'a J, extension: &str) -> Option<&'a J> {
    document.get("extensions")?.get(extension)?.get("installed")
}

/// An installed Extension's parts, their requests, approvals and states in
/// `org`, or `None` when the organization has not installed it.
pub async fn grants_of(
    db: &Database,
    org: &str,
    extension: &str,
    store_root: &Path,
) -> Result<Option<GrantsView>, ExtensionInstallError> {
    let document = owner_document(db, org).await?;
    let Some(installed) = installed_entry(&document, extension).cloned() else {
        return Ok(None);
    };
    let store_dir = store_root.join(extension);
    let name = extension.to_string();
    let doc = document.clone();
    let (envelopes, _) = tokio::task::spawn_blocking(move || {
        ah_extensions::installed_part_envelopes(&doc, &name, &store_dir)
    })
    .await
    .map_err(|error| ExtensionInstallError::Invalid(format!("read task failed: {error}")))??;
    let owner =
        TrustedGrants::from_document(&document, extension, TrustedScope::org_owner_record())
            .map_err(InstallError::from)?;
    let plugin_ids: BTreeMap<String, String> = installed
        .get(ah_extensions::UI_PLUGINS_KEY)
        .and_then(J::as_object)
        .map(|plugins| {
            plugins
                .iter()
                .filter_map(|(id, path)| Some((path.as_str()?.to_string(), id.clone())))
                .collect()
        })
        .unwrap_or_default();
    let states = ah_extensions::install::installed_part_states(&document, extension);
    let rows = document["extensions"][extension]["parts"].clone();
    let text = |key: &str| installed.get(key).and_then(J::as_str).unwrap_or_default().to_string();
    let parts = envelopes
        .iter()
        .map(|envelope| {
            let part = PartKey {
                part_type: envelope.subject().part_type(),
                part_id: envelope.subject().part_id().to_string(),
            };
            let type_key = serde_json::to_value(part.part_type)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            let row = &rows[&type_key][&part.part_id];
            let list = |key: &str| row.get(key).and_then(J::as_array).cloned().unwrap_or_default();
            PartGrantView {
                approved: owner
                    .grants()
                    .get(&part)
                    .map(|grant| grant.approved().clone())
                    .unwrap_or_default(),
                state: states.get(&part).copied(),
                effective: list("effective"),
                missing_required: list("missing-required"),
                planned: PlannedPart {
                    plugin_id: plugin_ids.get(&part.part_id).cloned(),
                    requested: envelope.requested().clone(),
                    required: envelope.required().clone(),
                    part,
                },
            }
        })
        .collect();
    Ok(Some(GrantsView {
        extension: extension.to_string(),
        version: text("version"),
        revision: text("revision"),
        publisher: text("publisher"),
        parts,
    }))
}

/// Apply `change` to an installed Extension's approvals in `org` and
/// re-resolve its parts' recorded states, so the next brokered use of each
/// part sees the change. Returns the parts' new states, or `None` when the
/// organization has not installed the Extension.
pub async fn change_approvals(
    db: Arc<Database>,
    org: &str,
    changed_by: Option<String>,
    extension: &str,
    store_root: &Path,
    change: ApprovalChange,
) -> Result<Option<Vec<ah_extensions::ResolvedPart>>, ExtensionInstallError> {
    let document = owner_document(&db, org).await?;
    let Some(revision) = installed_entry(&document, extension)
        .and_then(|installed| installed.get("revision"))
        .and_then(J::as_str)
        .map(str::to_string)
    else {
        return Ok(None);
    };
    let admin_doc = admin_document(&db, org).await?;
    let admin = TrustedGrants::from_document(
        &admin_doc,
        extension,
        TrustedScope::of(Scope::DbOrg).map_err(InstallError::from)?,
    )
    .map_err(InstallError::from)?;
    let store = OrgOwnerRecord::new(db, org, changed_by, tokio::runtime::Handle::current());
    let store_dir = store_root.join(extension);
    let name = extension.to_string();
    let parts = tokio::task::spawn_blocking(move || {
        let (envelopes, _) = ah_extensions::installed_part_envelopes(&document, &name, &store_dir)?;
        let by_part: BTreeMap<PartKey, CapabilityEnvelope> = envelopes
            .into_iter()
            .map(|envelope| {
                (
                    PartKey {
                        part_type: envelope.subject().part_type(),
                        part_id: envelope.subject().part_id().to_string(),
                    },
                    envelope,
                )
            })
            .collect();
        let runtime = server_runtime_support(&by_part);
        let apply = |current: &TrustedGrants,
                     envelopes: &[CapabilityEnvelope]|
         -> Result<TrustedGrants, InstallError> {
            apply_change(current, envelopes, &revision, &change)
        };
        ah_extensions::regrant_installed(ah_extensions::RegrantRequest {
            extra: &name,
            store_dir: &store_dir,
            fragment: &store,
            owner_scope: TrustedScope::org_owner_record(),
            change: &apply,
            admin: &admin,
            runtime: &runtime,
        })
    })
    .await
    .map_err(|error| ExtensionInstallError::Invalid(format!("regrant task failed: {error}")))??;
    Ok(Some(parts))
}

/// The approvals `change` leaves of `current`, each bound to the installed
/// revision of its part.
fn apply_change(
    current: &TrustedGrants,
    envelopes: &[CapabilityEnvelope],
    revision: &str,
    change: &ApprovalChange,
) -> Result<TrustedGrants, InstallError> {
    let envelope_of = |part: &PartKey| {
        envelopes
            .iter()
            .find(|envelope| {
                envelope.subject().part_type() == part.part_type
                    && envelope.subject().part_id() == part.part_id
            })
            .ok_or_else(|| {
                InstallError::Derivation(format!(
                    "the installed Extension has no {:?} part '{}'",
                    part.part_type, part.part_id
                ))
            })
    };
    // The approved sets from now on, by part. An approval of an older
    // revision approves nothing of this one and is dropped.
    let mut approved: BTreeMap<PartKey, BTreeSet<CapabilityAccess>> = current
        .grants()
        .iter()
        .filter(|(_, grant)| grant.revision() == revision)
        .map(|(part, grant)| (part.clone(), grant.approved().clone()))
        .collect();
    match change {
        ApprovalChange::Set(approvals) => {
            for approval in approvals {
                envelope_of(&approval.part)?;
                if approval.approved.is_empty() {
                    approved.remove(&approval.part);
                } else {
                    approved.insert(approval.part.clone(), approval.approved.clone());
                }
            }
        }
        ApprovalChange::Revoke { part, access } => {
            envelope_of(part)?;
            if let Some(set) = approved.get_mut(part) {
                set.remove(access);
                if set.is_empty() {
                    approved.remove(part);
                }
            }
        }
    }
    let mut next = TrustedGrants::empty(current.scope());
    if let Some(policy) = current.package_policy() {
        next = next.with_package_policy(policy);
    }
    for (part, policy) in current.plugin_policies() {
        next = next.with_plugin_policy(part.clone(), *policy)?;
    }
    for (part, set) in approved {
        let envelope = envelope_of(&part)?;
        next = next.with_grant(PartGrant::new(envelope.subject().clone(), revision, set)?);
    }
    Ok(next)
}

fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    if src.is_file() {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dest)?;
        return Ok(());
    }
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
