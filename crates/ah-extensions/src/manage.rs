// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extensions management service: pure, data-returning operations shared by the
//! `ah extensions` CLI and the REST surface (`/api/v1/extensions`), so the two never
//! diverge.
//!
//! Nothing here prints; callers render the returned data (human text, `--json`,
//! or a REST contract type). `add`/`install` reduce to the add-from-file
//! primitive ([`crate::load_extension`]); edits land in the `[extensions] default` set
//! at the chosen config scope via an array-aware read-modify-write; and the EX3
//! monotonic policy floor ([`crate::floor`]) composes the effective set.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use config_core::paths::Paths;
use config_core::provenance::Provenance;

use crate::audit::{PublishAuditRecord, PublishAuditSink, PublishDecision};
use crate::floor::{
    compose_layered_default_with_floor_in, layered_default_contributions, ref_identity,
};
use crate::market::{PublisherIdentity, Registry};
use crate::org::OrgContext;
use crate::provenance::{ExtensionProvenance, InstallSource};
use crate::replacement::{ContinuityBreak, InstalledTree, ReleaseFacts, continuity_breaks};
use crate::revocation::RevocationList;
use crate::schema::VersionIdentity;
use crate::store::{DirExtensionStore, extensions_store_root, extensions_store_roots, ref_name};
use crate::store_lock::ExtensionWriteLock;
use crate::trust_root::{NeedsTrustDecision, PublisherTrust, TrustRoot, key_fingerprint};
use crate::{Extension, ExtensionRef, load_extension};

/// The grant that gates an outward Marketplace publish
/// (`specs/Organizational-Context.md`).
pub const PUBLICATION_GRANT: &str = "publication.approve";

/// The config scope an `add`/`remove` edits (`user` | `repo` | `repo-user`).
/// The workspace scopes (`repo`/`repo-user`) are untrusted and surface the EX3
/// monotonic policy floor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExtensionsScope {
    /// The per-user config (`$AH_HOME/config.toml`) — the default.
    #[default]
    User,
    /// The repository config (`.agents/config.toml`) — untrusted (policy floor).
    Repo,
    /// The per-user repository config (`.agents/config.user.toml`) — untrusted.
    RepoUser,
}

impl ExtensionsScope {
    /// The scope token (`user` | `repo` | `repo-user`).
    pub fn as_str(self) -> &'static str {
        match self {
            ExtensionsScope::User => "user",
            ExtensionsScope::Repo => "repo",
            ExtensionsScope::RepoUser => "repo-user",
        }
    }

    /// Whether this is an untrusted workspace scope (policy floor applies).
    pub fn is_untrusted(self) -> bool {
        matches!(self, ExtensionsScope::Repo | ExtensionsScope::RepoUser)
    }

    /// Parse a scope token (`user` | `repo` | `repo-user`).
    pub fn parse(token: &str) -> Result<Self> {
        match token {
            "user" => Ok(ExtensionsScope::User),
            "repo" => Ok(ExtensionsScope::Repo),
            "repo-user" => Ok(ExtensionsScope::RepoUser),
            other => bail!("unsupported scope '{other}'; expected user, repo, or repo-user"),
        }
    }

    /// The configuration layer a write at this scope lands in.
    pub fn config_scope(self) -> config_core::Scope {
        match self {
            ExtensionsScope::User => config_core::Scope::User,
            ExtensionsScope::Repo => config_core::Scope::Repo,
            ExtensionsScope::RepoUser => config_core::Scope::RepoUser,
        }
    }

    /// The config file a write at this scope lands in.
    pub fn config_path(self, paths: &Paths) -> Result<PathBuf> {
        match self {
            ExtensionsScope::User => Ok(paths.user.clone()),
            ExtensionsScope::Repo => paths
                .repo
                .clone()
                .ok_or_else(|| anyhow::anyhow!("repo scope is unavailable outside a repository")),
            ExtensionsScope::RepoUser => paths.repo_user.clone().ok_or_else(|| {
                anyhow::anyhow!("repo-user scope is unavailable outside a repository")
            }),
        }
    }
}

/// One MCP server the Extension declares — the network-egress / command-execution
/// audit surface (EX7). An `http`/`sse` server reaches `url`; a `stdio`/`local`
/// server executes `command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerAudit {
    /// The MCP server name.
    pub name: String,
    /// The transport (`stdio` | `local` | `http` | `sse`).
    pub transport: String,
    /// The egress endpoint for `http`/`sse` transports (the network the Extension
    /// reaches), if declared.
    pub url: Option<String>,
    /// The executed command for `stdio`/`local` transports, if declared.
    pub command: Option<String>,
}

/// One credential the Extension requires — the secret-access audit surface (EX7),
/// including the declared capability `scopes` the secret is limited to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialAudit {
    /// The credential name (vault lookup key).
    pub name: String,
    /// The credential class (`api_key` | `oauth_subscription` | `bearer_token`).
    pub kind: String,
    /// The declared capability scopes the credential is limited to.
    pub scopes: Vec<String>,
    /// Where the resolved secret is injected (`env:FIGMA_API_KEY`, `file:…`,
    /// `keychain:…`).
    pub inject_as: String,
}

/// A parsed Extension manifest summary (the `info` payload) — the capability-audit
/// surface presented before install and recorded for review.
#[derive(Debug, Clone)]
pub struct ExtensionInfoData {
    /// The Extension name.
    pub name: String,
    /// The semantic version string.
    pub version: String,
    /// One-line description.
    pub description: String,
    /// Warning that the Extension requests security-sensitive access, not a grant.
    pub privileged: bool,
    /// The blake3 content address over the manifest + payload.
    pub content_address: String,
    /// Skill payload paths.
    pub skills: Vec<String>,
    /// Declared MCP servers (name, transport, and egress `url` / executed
    /// `command`) — the network-egress audit surface.
    pub mcp_servers: Vec<McpServerAudit>,
    /// Required credentials (name, kind, and declared `scopes`) — the
    /// secret-access audit surface.
    pub credentials: Vec<CredentialAudit>,
    /// Plugin names.
    pub plugins: Vec<String>,
    /// UI plugin directories, distinct from agent-native and Active Proxy parts.
    pub ui_plugins: Vec<String>,
    /// Captured typed Active Proxy requests; never reopened by consumers.
    pub active_proxy_plugins: Vec<ah_domain_types::active_proxy::ActiveProxyInspection>,
    /// Derived session classification, not correction enablement.
    pub affects_sessions: bool,
}

impl ExtensionInfoData {
    /// Summarize an already-loaded Extension's manifest into the capability-audit
    /// surface. Shared by the installed-Extension `info` path and the Marketplace
    /// browse catalog ([`crate::market::Registry::list_published`]).
    pub fn from_extra(extra: &Extension) -> Self {
        let manifest = &extra.manifest;
        ExtensionInfoData {
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            privileged: extra.is_privileged(),
            content_address: extra.content_address().to_string(),
            skills: manifest.skills.iter().map(|s| s.path.clone()).collect(),
            mcp_servers: manifest
                .mcp_servers
                .iter()
                .map(|m| McpServerAudit {
                    name: m.name.clone(),
                    transport: format!("{:?}", m.transport_type).to_lowercase(),
                    url: m.url.clone(),
                    command: m.command.clone(),
                })
                .collect(),
            credentials: manifest
                .credentials
                .iter()
                .map(|c| CredentialAudit {
                    name: c.name.clone(),
                    kind: format!("{:?}", c.kind).to_lowercase(),
                    scopes: c.scopes.clone(),
                    inject_as: c.inject_as.target_key(),
                })
                .collect(),
            plugins: manifest.plugins.iter().map(|p| p.name.clone()).collect(),
            ui_plugins: manifest.ui_plugins.iter().map(|p| p.path.clone()).collect(),
            active_proxy_plugins: extra.active_proxy_inspection().to_vec(),
            affects_sessions: manifest.affects_sessions(),
        }
    }
}

/// The effective default set, floor-clamped, plus the clamp diagnostics.
#[derive(Debug, Clone, Default)]
pub struct DefaultSet {
    /// The effective layered default after the monotonic policy floor.
    pub effective: Vec<String>,
    /// Human-readable clamp diagnostics.
    pub clamped: Vec<String>,
}

/// The result of a mutating operation (`add`/`remove`/`install`).
#[derive(Debug, Clone, Default)]
pub struct MutationOutcome {
    /// The resulting `[extensions] default` list at the edited scope.
    pub default: Vec<String>,
    /// An honest warning when a privileged Extension is added at an untrusted scope
    /// (the EX3 monotonic policy floor may clamp it at launch).
    pub floor_warning: Option<String>,
    /// An honest warning when an UNSIGNED/untrusted source was installed under
    /// the `warn` trust policy (EX7). `None` when the source was signed +
    /// trust-anchored or the policy allowed it silently.
    pub trust_warning: Option<String>,
}

/// Disposition for an unsigned/untrusted Extension source under the trust policy —
/// the runtime classification of `[extensions.trust] unsigned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsignedDisposition {
    /// Refuse to install (fail closed).
    Refuse,
    /// Install with a surfaced warning.
    Warn,
    /// Install silently.
    Allow,
}

/// The install-time trust policy (EX7): how to treat an unsigned/untrusted
/// source, plus a hard `require_signature` switch. Classified downstream from
/// the raw `[extensions.trust]` config (`ah-config-types`) so this crate carries no
/// config dependency.
///
/// A source signed by a **trusted** key (the built-in first-party key, or a key
/// pinned in the configured publisher trust root, [`crate::trust_root`]) always
/// installs cleanly; the policy governs the **untrusted** paths: a local
/// `--from` directory, and a registry artifact signed by a key only the
/// registry offers (an unpinned publisher), which is treated as unsigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustPolicy {
    /// How to treat an unsigned/untrusted source.
    pub unsigned: UnsignedDisposition,
    /// When `true`, every install must be trust-anchored: an unsigned source is
    /// refused regardless of `unsigned`.
    pub require_signature: bool,
}

impl Default for TrustPolicy {
    /// The engine default: an unsigned source installs but is **warned** about;
    /// signatures are not required. This preserves the local `--from` developer
    /// workflow while making the unsigned posture honest, and never weakens the
    /// always-verify Marketplace path (a signed source is unaffected).
    fn default() -> Self {
        Self {
            unsigned: UnsignedDisposition::Warn,
            require_signature: false,
        }
    }
}

impl TrustPolicy {
    /// Build a policy from raw config tokens (`[extensions.trust]`), classifying the
    /// `unsigned` disposition string (`refuse` | `warn` | `allow`) downstream so
    /// this crate carries no `ah-config-types` dependency. An unrecognized /
    /// absent token falls back to the engine default (`warn`).
    pub fn from_tokens(unsigned: Option<&str>, require_signature: Option<bool>) -> Self {
        let default = Self::default();
        let unsigned = match unsigned {
            Some("refuse") => UnsignedDisposition::Refuse,
            Some("warn") => UnsignedDisposition::Warn,
            Some("allow") => UnsignedDisposition::Allow,
            _ => default.unsigned,
        };
        Self {
            unsigned,
            require_signature: require_signature.unwrap_or(default.require_signature),
        }
    }

    /// The effective disposition for an unsigned source: `require_signature`
    /// forces [`UnsignedDisposition::Refuse`].
    fn unsigned_disposition(&self) -> UnsignedDisposition {
        if self.require_signature {
            UnsignedDisposition::Refuse
        } else {
            self.unsigned
        }
    }

    /// Enforce the policy for a source. `signed` is `true` when the source
    /// carried a signature by a trusted key (first-party or pinned).
    ///
    /// - Signed ⇒ `Ok(None)` (installs cleanly under any policy).
    /// - Unsigned + `allow` ⇒ `Ok(None)`.
    /// - Unsigned + `warn` ⇒ `Ok(Some(warning))` (install, surface the warning).
    /// - Unsigned + `refuse` (or `require_signature`) ⇒ `Err` (fail closed).
    pub fn enforce(&self, signed: bool, name: &str) -> Result<Option<String>> {
        if signed {
            return Ok(None);
        }
        match self.unsigned_disposition() {
            UnsignedDisposition::Allow => Ok(None),
            UnsignedDisposition::Warn => Ok(Some(format!(
                "Extension '{name}' is being installed from an UNSIGNED / untrusted source (no \
                 trust-anchored signature). Its declared capabilities are not vouched for by a \
                 publisher key. Review `ah extensions info {name}` before enabling it. \
                 (`[extensions.trust] unsigned = \"refuse\"` to fail closed.)"
            ))),
            UnsignedDisposition::Refuse => bail!(
                "refusing to install Extension '{name}': the source is UNSIGNED / untrusted and the \
                 trust policy is `refuse` (or `require-signature = true`). Install a signed Extension \
                 from a Marketplace registry, or relax `[extensions.trust]`."
            ),
        }
    }

    /// Enforce the policy for a registry artifact signed by a key no configured
    /// trust root pins. Such a source is untrusted exactly like an unsigned
    /// one: `refuse` (or `require-signature`) refuses it with the
    /// [`InstallApprovalNeeded::NeedsTrustDecision`] a caller can put to a
    /// person; `warn` installs it with a warning naming the key's fingerprint;
    /// `allow` installs it silently. Nothing here pins the key.
    pub fn enforce_unpinned(
        &self,
        name: &str,
        decision: &NeedsTrustDecision,
    ) -> Result<Option<String>> {
        match self.unsigned_disposition() {
            UnsignedDisposition::Allow => Ok(None),
            UnsignedDisposition::Warn => Ok(Some(format!(
                "Extension '{name}' is signed by publisher '{}' (key {}), which no configured \
                 publisher trust root pins: the registry that offered the key cannot vouch for it, \
                 so the Extension is installed as UNTRUSTED (third-party; its site packs need a \
                 person's approval). Check the fingerprint with the publisher and pin the key \
                 to trust it. (`[extensions.trust] unsigned = \"refuse\"` to fail closed.)",
                decision.publisher, decision.fingerprint
            ))),
            UnsignedDisposition::Refuse => Err(InstallApprovalNeeded::NeedsTrustDecision {
                name: name.to_string(),
                decision: decision.clone(),
            }
            .into()),
        }
    }
}

/// An install a person can unblock: the caller shows the question (with the
/// fingerprints it carries), and retries with the person's answer.
///
/// Returned inside the `anyhow` error of [`install_extra`]; find it with
/// `error.downcast_ref::<InstallApprovalNeeded>()`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstallApprovalNeeded {
    /// The artifact is signed by a key no configured trust root pins, and the
    /// trust policy refuses untrusted sources. "Trust this publisher key?":
    /// a yes is [`crate::trust_root::pin_publisher`], then a retry.
    #[error(
        "refusing to install Extension '{name}': the trust policy is `refuse` (or \
         `require-signature = true`) and {decision}. To trust it, pin the key in the publisher \
         trust root (`[[publishers]]` in extension-publishers.toml beside your configuration file)"
    )]
    NeedsTrustDecision {
        /// The Extension being installed.
        name: String,
        /// The publisher and the fingerprint of the offered key.
        decision: NeedsTrustDecision,
    },
    /// The Extension requests privileged access
    /// ([`crate::ExtensionManifest::is_privileged`]: credentials, MCP servers,
    /// plugins, site packs, programs) and is signed by a key no configured
    /// trust root pins. Under every trust policy that needs a pinned publisher
    /// or a person's yes for this exact key (#634). "Install it from this
    /// key?": a yes is a retry with [`InstallApprovals::unpinned_publisher`]
    /// set to the decision's fingerprint; "trust this key from now on" is
    /// [`crate::trust_root::pin_publisher`], then a retry.
    #[error(
        "refusing to install Extension '{name}': it requests privileged access and {decision}. \
         Check the fingerprint with the publisher, then approve installing from this exact key, \
         or pin the key in the publisher trust root (`[[publishers]]` in \
         extension-publishers.toml beside your configuration file)"
    )]
    NeedsUnpinnedPublisherApproval {
        /// The Extension being installed.
        name: String,
        /// The publisher and the fingerprint of the offered key.
        decision: NeedsTrustDecision,
    },
    /// The Extension is installed from another publisher account or key (or
    /// from a source that recorded none: a local `--from` install, or a record
    /// from before keys were recorded), and the candidate would replace it.
    /// "Replace it with this publisher's key?": a yes is a retry with
    /// [`InstallApprovals::publisher_change`] set to `new_fingerprint`.
    #[error(
        "refusing to install Extension '{name}': it would replace {} with publisher \
         '{new_publisher}' (key {new_fingerprint}). Check the new key with the publisher, then \
         approve this exact publisher change to proceed",
        describe_installed_publisher(.old_publisher, .old_fingerprint)
    )]
    NeedsPublisherChangeApproval {
        /// The Extension being installed.
        name: String,
        /// The installed Extension's publisher, if it recorded one.
        old_publisher: Option<String>,
        /// The fingerprint of the installed publisher's key, if recorded.
        old_fingerprint: Option<String>,
        /// The candidate's publisher.
        new_publisher: String,
        /// The fingerprint of the candidate's key: the value to approve.
        new_fingerprint: String,
    },
    /// A local, unsigned `--from` tree would replace an install a publisher
    /// signed (SEC-419). "Replace it with this unsigned copy?": a yes is a retry
    /// with [`InstallApprovals::unsigned_replacement`].
    #[error(
        "refusing to install Extension '{name}' from a local directory: it would replace {} \
         with an UNSIGNED copy; approve replacing the signed install to proceed",
        describe_installed_publisher(.old_publisher, .old_fingerprint)
    )]
    NeedsUnsignedReplacementApproval {
        /// The Extension being installed.
        name: String,
        /// The installed copy's publisher.
        old_publisher: Option<String>,
        /// The fingerprint of the installed publisher's key, if recorded.
        old_fingerprint: Option<String>,
    },
    /// The candidate is older than the installed version, or their release
    /// order cannot be established (a version that is not SemVer). A yes is a
    /// retry with [`InstallApprovals::allow_downgrade`].
    #[error(
        "refusing to install Extension '{name}' {candidate}: {} and {candidate} is not a later \
         release; approve the downgrade to proceed",
        describe_installed_version(.installed)
    )]
    NeedsDowngradeApproval {
        /// The Extension being installed.
        name: String,
        /// The installed version, if it can be read.
        installed: Option<String>,
        /// The candidate version.
        candidate: String,
    },
}

fn describe_installed_publisher(
    publisher: &Option<String>,
    fingerprint: &Option<String>,
) -> String {
    match (publisher, fingerprint) {
        (Some(publisher), Some(fingerprint)) => {
            format!("the installed copy from publisher '{publisher}' (key {fingerprint})")
        }
        (Some(publisher), None) => {
            format!("the installed copy from publisher '{publisher}' (key not recorded)")
        }
        (None, _) => "the installed copy, which records no publisher".to_string(),
    }
}

fn describe_installed_version(installed: &Option<String>) -> String {
    match installed {
        Some(installed) => format!("{installed} is installed"),
        None => "the installed version cannot be read".to_string(),
    }
}

/// A person's answers to the questions an install from a registry can raise.
/// The default answers nothing: a publisher change and a downgrade are both
/// refused, with the [`InstallApprovalNeeded`] that names what to approve.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallApprovals {
    /// The fingerprint (`SHA256:…`, [`key_fingerprint`]) of the new publisher
    /// key the person approved replacing the installed Extension's publisher
    /// with. It approves exactly that key: a candidate signed by any other key
    /// still needs its own approval.
    pub publisher_change: Option<String>,
    /// Install a version older than the installed one, or one whose release
    /// order relative to it cannot be established.
    pub allow_downgrade: bool,
    /// The fingerprint of a key no trust root pins that the person approved
    /// installing a privileged Extension from, without pinning it (#634). It
    /// approves exactly that key, for this install: the key stays unpinned,
    /// so the Extension stays third-party and its site packs still ask.
    pub unpinned_publisher: Option<String>,
    /// Replace an install a publisher signed with a local, unsigned `--from`
    /// tree.
    pub unsigned_replacement: bool,
}

/// Refuse an install from a registry that would silently replace the
/// installed `name` with another publisher's artifact or with an earlier
/// release ([`require_continuity`], against what the installed copy's
/// provenance records). A first install continues nothing and passes.
fn check_install_continuity(
    name: &str,
    verified: &crate::market::VerifiedArtifact,
    approvals: &InstallApprovals,
) -> Result<()> {
    require_installed_continuity(name, &ReleaseFacts::of_artifact(verified), approvals)
}

/// Hold `incoming` to the continuity rule against the tree installed for
/// `name` in the local store, if any.
fn require_installed_continuity(
    name: &str,
    incoming: &ReleaseFacts<'_>,
    approvals: &InstallApprovals,
) -> Result<()> {
    let tree = store_dir_for(name).and_then(|dir| InstalledTree::read(name, &dir));
    let installed: Vec<ReleaseFacts<'_>> = tree.iter().map(InstalledTree::facts).collect();
    require_continuity(name, &installed, incoming, approvals)
}

/// The continuity rule every install over an existing copy applies, the CLI's
/// and the server's alike (SEC-419, SEC-635): [`continuity_breaks`], against each
/// installed copy (the installed tree's provenance, and an install record).
/// The candidate must come from the publisher the copy records, continuing it
/// (the same account signing with the same key), and must not be an earlier
/// release, or one whose release order cannot be established
/// ([`crate::version_order`]), nor reuse the installed version for other
/// bytes. Each break is refused with the [`InstallApprovalNeeded`] naming
/// exactly what to approve, unless `approvals` approves exactly that:
///
/// - another publisher: [`InstallApprovals::publisher_change`] holding the new
///   key's fingerprint; an unsigned candidate over a signed copy:
///   [`InstallApprovals::unsigned_replacement`];
/// - an earlier or unordered release, or other bytes under the installed
///   version: [`InstallApprovals::allow_downgrade`].
pub(crate) fn require_continuity(
    name: &str,
    installed: &[ReleaseFacts<'_>],
    incoming: &ReleaseFacts<'_>,
    approvals: &InstallApprovals,
) -> Result<()> {
    // A person approves a key by its fingerprint; a candidate key that has
    // none is refused before anything is compared.
    let new_fingerprint = incoming.publisher_key.map(key_fingerprint).transpose()?;
    for copy in installed {
        for broken in continuity_breaks(copy, incoming) {
            match broken {
                ContinuityBreak::ExtensionChanged {
                    installed,
                    incoming,
                } => bail!(
                    "refusing to install Extension '{incoming}' over the installed Extension \
                     '{installed}'"
                ),
                ContinuityBreak::PublisherChanged { .. } => {
                    let old_fingerprint = copy.publisher_key.map(key_fingerprint).transpose()?;
                    match (incoming.publisher, new_fingerprint.as_deref()) {
                        (Some(new_publisher), Some(new_fingerprint)) => {
                            if approvals.publisher_change.as_deref() != Some(new_fingerprint) {
                                return Err(InstallApprovalNeeded::NeedsPublisherChangeApproval {
                                    name: name.to_string(),
                                    old_publisher: copy.publisher.map(str::to_string),
                                    old_fingerprint,
                                    new_publisher: new_publisher.to_string(),
                                    new_fingerprint: new_fingerprint.to_string(),
                                }
                                .into());
                            }
                        }
                        _ => {
                            if !approvals.unsigned_replacement {
                                return Err(
                                    InstallApprovalNeeded::NeedsUnsignedReplacementApproval {
                                        name: name.to_string(),
                                        old_publisher: copy.publisher.map(str::to_string),
                                        old_fingerprint,
                                    }
                                    .into(),
                                );
                            }
                        }
                    }
                }
                ContinuityBreak::ImmutableVersionChanged { .. }
                | ContinuityBreak::ReleaseOrdering(_) => {
                    if !approvals.allow_downgrade {
                        return Err(InstallApprovalNeeded::NeedsDowngradeApproval {
                            name: name.to_string(),
                            installed: copy.version.map(str::to_string),
                            candidate: incoming.version.unwrap_or("(no version)").to_string(),
                        }
                        .into());
                    }
                }
            }
        }
    }
    Ok(())
}

/// Refuse a name that is not an Extension name ([`crate::store::is_store_name`])
/// before anything is read, locked or written for it, so a name from a request
/// (`POST /api/v1/extensions`, `DELETE /api/v1/extensions/{name}?purge=true`)
/// never reaches a path outside the store (SEC-635).
fn require_extension_name(name: &str) -> Result<()> {
    if crate::store::is_store_name(name) {
        Ok(())
    } else {
        bail!("{}", crate::store_lock::not_an_extension_name(name))
    }
}

/// Take the write lock of `name` in the writable local store
/// ([`crate::store_lock`]): held from a writer's continuity check to the end
/// of its write.
fn lock_extension(name: &str) -> Result<ExtensionWriteLock> {
    ExtensionWriteLock::acquire(&extensions_store_root(), name)
        .with_context(|| format!("failed to lock Extension '{name}' for writing"))
}

/// Compose the floor-clamped effective layered default from the resolved
/// config's provenance.
pub fn effective_default(provenance: &Provenance) -> DefaultSet {
    let per_scope = layered_default_contributions(provenance);
    let store = DirExtensionStore::new(extensions_store_roots());
    let composed = compose_layered_default_with_floor_in(&per_scope, provenance, |reference| {
        store
            .extra_dir(&ref_name(reference))
            .and_then(|dir| load_extension(&dir).ok())
            .map(|e| e.is_privileged())
    });
    DefaultSet {
        effective: composed.effective,
        clamped: composed.clamped.iter().map(|d| d.reason.clone()).collect(),
    }
}

/// Extension names installed in the local store (`<root>/<name>/extension.toml`, or
/// the legacy `extra.toml`).
pub fn installed_extensions() -> Vec<String> {
    let mut names = Vec::new();
    for root in extensions_store_roots() {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if ah_config_types::extensions::MANIFEST_FILENAMES
                .iter()
                .any(|manifest| path.join(manifest).is_file())
            {
                if let Some(name) = entry.file_name().to_str() {
                    if !names.iter().any(|n| n == name) {
                        names.push(name.to_string());
                    }
                }
            }
        }
    }
    names.sort();
    names
}

/// Locate an Extension's source directory in the local store.
pub fn store_dir_for(name: &str) -> Option<PathBuf> {
    DirExtensionStore::new(extensions_store_roots()).extra_dir(name)
}

/// Load and summarize an installed Extension's manifest.
pub fn extension_info(name: &str) -> Result<ExtensionInfoData> {
    let dir = store_dir_for(name).ok_or_else(|| {
        anyhow::anyhow!(
            "Extension '{name}' is not installed in the local store ({}); add it with \
             `ah extensions add {name} --from <path>`",
            extensions_store_root().display()
        )
    })?;
    let extra = load_extension(&dir)
        .with_context(|| format!("failed to load Extension '{name}' from {}", dir.display()))?;
    Ok(ExtensionInfoData::from_extra(&extra))
}

/// Recursively copy an Extension source tree into the store at `dst`, replacing any
/// existing tree so a re-add is idempotent.
fn materialize_into_store(src: &Path, dst: &Path) -> Result<()> {
    if src == dst {
        return Ok(());
    }
    if dst.exists() {
        std::fs::remove_dir_all(dst)
            .with_context(|| format!("failed to clear existing store dir {}", dst.display()))?;
    }
    copy_dir_recursive(src, dst)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("failed to create {}", dst.display()))?;
    for entry in
        std::fs::read_dir(src).with_context(|| format!("failed to read {}", src.display()))?
    {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).with_context(|| {
                format!("failed to copy {} -> {}", from.display(), to.display())
            })?;
        }
    }
    Ok(())
}

/// The shared add-from-file path: validate the source with
/// [`load_local_source`], materialize it into the store under `name`, and
/// return the loaded Extension. The caller holds `name`'s write lock and has
/// applied the continuity rule.
fn add_from_file(name: &str, from: &Path) -> Result<Extension> {
    let extra = load_local_source(name, from)?;
    let dst = extensions_store_root().join(name);
    materialize_into_store(from, &dst)?;
    Ok(extra)
}

/// The `--from` path of `install` and `add` (SEC-419, SEC-635). A local tree is
/// unsigned: it continues only an unsigned install, and like any release it
/// must not go backwards ([`require_continuity`]). The check, the copy into
/// the store and the provenance record happen under `name`'s write lock, so
/// no other writer replaces the tree between them.
fn add_local_source(name: &str, from: &Path, approvals: &InstallApprovals) -> Result<Extension> {
    require_extension_name(name)?;
    let _lock = lock_extension(name)?;
    let extra = load_local_source(name, from)?;
    let incoming = ReleaseFacts {
        extension: name,
        publisher: None,
        publisher_key: None,
        version: Some(&extra.manifest.version),
        content: None,
    };
    require_installed_continuity(name, &incoming, approvals)?;
    materialize_into_store(from, &extensions_store_root().join(name))?;
    // A local `--from` source is UNSIGNED: record unsigned provenance (D3).
    record_provenance(name, &ExtensionProvenance::local_unsigned_from(from))?;
    Ok(extra)
}

/// Validate a source tree for `name` with [`load_extension`]: its manifest
/// names `name`, it runs on this host, and it does not enable itself.
fn load_local_source(name: &str, from: &Path) -> Result<Extension> {
    let extra = load_extension(from)
        .with_context(|| format!("failed to load Extension from {}", from.display()))?;
    if extra.manifest.name != name {
        bail!(
            "Extension manifest name '{}' does not match the requested name '{name}' \
             (the store key and the `[extensions] default` reference must agree)",
            extra.manifest.name
        );
    }
    validate_host_compatibility(&extra)?;
    // `default_enabled` is a built-in's declaration (`specs/Extensions.md`
    // §"Built-in Extensions"): an installed Extension is enabled by
    // configuration alone, so a manifest asking to enable itself by default is
    // refused rather than having the declaration silently ignored.
    if extra.manifest.default_enabled.is_some() {
        bail!(
            "Extension '{name}' declares `default_enabled`, which only a built-in Extension \
             (ah-lib://extensions/{name}) may declare; remove it and enable the Extension with \
             `ah extensions enable {name}`"
        );
    }
    Ok(extra)
}

/// Installation is host-specific, unlike structural Marketplace inspection.
/// This preflight occurs before store/config mutation; it does not implement
/// atomic installation, approve requests, or assert runtime availability.
fn validate_host_compatibility(extra: &Extension) -> Result<()> {
    for part in extra.active_proxy_inspection() {
        if !crate::active_proxy::host_compatible(&part.manifest) {
            bail!(
                "Active Proxy part '{}' is incompatible with this host/platform/protocol",
                part.id
            );
        }
    }
    Ok(())
}

/// Record the D3 publisher-provenance sidecar (`.provenance.toml`) for a
/// just-installed Extension in the store, so the launch trust tier can later tell a
/// known-publisher install from an unsigned/hand-placed one. Written AFTER the
/// tree is materialized (materialization clears the store dir first).
fn record_provenance(name: &str, provenance: &ExtensionProvenance) -> Result<()> {
    provenance
        .write_to_store_dir(&extensions_store_root().join(name))
        .with_context(|| format!("failed to record install provenance for Extension '{name}'"))
}

/// Build the honest floor warning for a privileged Extension added at an untrusted
/// scope, or `None` when it does not apply.
fn floor_warning(scope: ExtensionsScope, privileged: bool, name: &str) -> Option<String> {
    if scope.is_untrusted() && privileged {
        Some(format!(
            "Extension '{name}' is privileged (requests security-sensitive access; not authority) and is being added at \
             the untrusted '{}' scope. The monotonic policy floor may CLAMP this request at launch \
             unless a trusted (user/system) scope already permits it. See `ah config \
             --explain-security`.",
            scope.as_str()
        ))
    } else {
        None
    }
}

/// Array-aware read-modify-write of the `[extensions] default` list in a single
/// scope's config file. De-duplicates by Extension **name identity** (a bare `name`
/// and a pinned `name@version` are the same Extension), then either appends
/// `element` (`add = true`) or drops every entry sharing its identity
/// (`add = false`). When the resulting list is empty the key is removed entirely
/// rather than leaving a `default = []` that would wholesale-clear lower scopes
/// on merge. Returns the resulting list.
///
/// Refused, with nothing written, when a pin bound below `scope` covers
/// `extensions.default` (`enforced = ["extensions"]` in the system file, say): the merge
/// would discard the edit, and reporting it done is the failure
/// `specs/Configuration.md` §"Admin-enforced values" forbids.
pub fn write_extras_default(
    scope: ExtensionsScope,
    paths: &Paths,
    element: &str,
    add: bool,
) -> Result<Vec<String>> {
    let path = scope.config_path(paths)?;
    config_core::load_all(paths, None)?.provenance.refuse_pinned_write(
        "set",
        "extensions.default",
        scope.config_scope(),
    )?;
    let identity = ref_identity(element);

    // A format-preserving patch committed through the shared compare-and-swap
    // writer (`specs/Configuration.md`, "Writing configuration files"): it
    // creates the directory, keeps the file's mode, writes through a
    // dotfiles-managed symlink, keeps every comment and other key, and is
    // re-applied on top of a concurrent change instead of overwriting it. The
    // list it leaves is recorded on every run, so the result is the last one.
    let result = std::cell::RefCell::new(Vec::<String>::new());
    let edit = |document: &mut config_core::writer::toml_edit::Document| -> Result<()> {
        let mut entries: Vec<toml::Value> = Vec::new();
        if let Some(existing) = document
            .get("extensions")
            .and_then(|extensions| extensions.as_table_like())
            .and_then(|extensions| extensions.get("default"))
            .and_then(|default| default.as_array())
        {
            for value in existing.iter() {
                // Non-string entries are kept as they are (the loader reports
                // them); only string references take part in identity.
                let kept = match value.as_str() {
                    Some(entry) => (ref_identity(entry) != identity)
                        .then(|| toml::Value::String(entry.to_string())),
                    None => format!("v = {}", value.to_string().trim())
                        .parse::<toml::Table>()
                        .ok()
                        .and_then(|mut table| table.remove("v")),
                };
                if let Some(kept) = kept {
                    entries.push(kept);
                }
            }
        }
        if add {
            entries.push(toml::Value::String(element.to_string()));
        }
        *result.borrow_mut() =
            entries.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();

        let root = document.as_table_mut();
        if root.get("extensions").is_some_and(|item| item.as_table_like().is_none()) {
            anyhow::bail!("[extensions] in '{}' is not a table", path.display());
        }
        if entries.is_empty() {
            // No `default = []`: an empty list would wholesale-clear lower scopes.
            if let Some(extensions) =
                root.get_mut("extensions").and_then(|item| item.as_table_like_mut())
            {
                extensions.remove("default");
            }
        } else {
            config_core::writer::set_item_at(
                document,
                &["extensions", "default"],
                &toml::Value::Array(entries),
            )?;
        }
        Ok(())
    };
    config_core::writer::edit_config_cas(
        &path,
        &edit,
        &config_core::writer::CasOptions::default(),
    )?;
    Ok(result.into_inner())
}

/// Add `name` to the `[extensions] default` set at `scope`. When `from` is set, the
/// tree is added-from-file into the store first; otherwise `name` must already
/// exist in the store.
pub fn add_extra(
    paths: &Paths,
    name: &str,
    from: Option<&Path>,
    scope: ExtensionsScope,
    policy: &TrustPolicy,
) -> Result<MutationOutcome> {
    // A local `--from` directory is an UNSIGNED source; enforce the trust policy
    // BEFORE it lands in the store (fail closed under `refuse`). Adding a name
    // already in the store introduces no new source, so no trust decision.
    let (privileged, trust_warning) = if let Some(from) = from {
        require_extension_name(name)?;
        let trust_warning = policy.enforce(false, name)?;
        // The continuity rule, with nothing approved: `add` asks no one, so a
        // tree that does not continue the installed copy is refused here and
        // a person approves it through `install --from` instead.
        let extra = add_local_source(name, from, &InstallApprovals::default())?;
        (extra.is_privileged(), trust_warning)
    } else {
        let privileged = match store_dir_for(name) {
            Some(dir) => {
                let extra = load_extension(&dir).with_context(|| {
                    format!("failed to load Extension '{name}' from {}", dir.display())
                })?;
                validate_host_compatibility(&extra)?;
                extra.is_privileged()
            }
            None => bail!(
                "Extension '{name}' is not installed in the local store; pass `--from <path>` to add \
                 it from a local source, or `ah extensions install {name}` (Marketplace — EX6)"
            ),
        };
        (privileged, None)
    };

    let warning = floor_warning(scope, privileged, name);
    let default = write_extras_default(scope, paths, name, true)?;
    Ok(MutationOutcome {
        default,
        floor_warning: warning,
        trust_warning,
    })
}

/// Remove `name` from the `[extensions] default` set at `scope`, optionally purging
/// the Extension's files from the store.
pub fn remove_extra(
    paths: &Paths,
    name: &str,
    scope: ExtensionsScope,
    purge: bool,
) -> Result<Vec<String>> {
    // A purge reaches the store, so its name is checked before anything
    // changes: the default set, the lock and the store are all left alone.
    if purge {
        require_extension_name(name)?;
    }
    let default = write_extras_default(scope, paths, name, false)?;
    if purge {
        let _lock = lock_extension(name)?;
        if let Some(dir) = store_dir_for(name) {
            std::fs::remove_dir_all(&dir)
                .with_context(|| format!("failed to purge store dir {}", dir.display()))?;
        }
    }
    Ok(default)
}

/// Install `spec` (`name[@version]`). Three sources, in precedence order:
///
/// 1. `from` — a local source directory (the EX5 path); `install` reduces to the
///    same add-from-file primitive as `add --from`.
/// 2. `marketplace` — a signed registry root (an outward Marketplace mirror or a
///    workspace's `.ah/org/extensions`): the artifact is fetched into a temp dir and
///    its Ed25519 signature verified *before* it reduces to add-from-file. The
///    key is the configured trust root's for a first-party or pinned publisher
///    (loaded for `paths`, never from the registry); a key only the registry
///    offers is an unpinned publisher, governed by `policy` like an unsigned
///    source. No separate download-and-apply code.
/// 3. neither — an error explaining how to supply a source.
///
/// An install from a registry over an installed Extension must continue it:
/// another publisher's account or key, or an earlier release, is refused with
/// the [`InstallApprovalNeeded`] a caller puts to a person
/// ([`install_extra_with`] carries the answers). The latest release is chosen
/// by SemVer precedence ([`crate::version_order`]).
pub fn install_extra(
    paths: &Paths,
    spec: &str,
    from: Option<&Path>,
    scope: ExtensionsScope,
    marketplace: Option<&Path>,
    policy: &TrustPolicy,
) -> Result<MutationOutcome> {
    install_extra_with(
        paths,
        spec,
        from,
        scope,
        marketplace,
        policy,
        &InstallApprovals::default(),
    )
}

/// [`install_extra`] with a person's answers to the questions it can raise: a
/// publisher change and a downgrade ([`InstallApprovals`]).
pub fn install_extra_with(
    paths: &Paths,
    spec: &str,
    from: Option<&Path>,
    scope: ExtensionsScope,
    marketplace: Option<&Path>,
    policy: &TrustPolicy,
    approvals: &InstallApprovals,
) -> Result<MutationOutcome> {
    let reference = spec
        .parse::<ExtensionRef>()
        .map_err(|err| anyhow::anyhow!("invalid Extension reference '{spec}': {err}"))?;
    let name = reference.name.clone();

    let (staged, trust_warning): (Extension, Option<String>) = if let Some(from) = from {
        // A local `--from` directory is an UNSIGNED source: enforce trust first.
        let trust_warning = policy.enforce(false, &name)?;
        // SEC-419, SEC-635: an unsigned tree does not silently replace an install a
        // publisher signed, nor an installed release with an earlier one.
        let staged = add_local_source(&name, from, approvals)?;
        (staged, trust_warning)
    } else if let Some(market_root) = marketplace {
        // Fetch → verify → add-from-file. `fetch_verified` verifies the Ed25519
        // signature AND refuses a revoked artifact. Which key verifies is the
        // configured trust root's business, loaded for `paths` and never from
        // the registry: a first-party or pinned publisher is verified with its
        // trusted key and installs cleanly under any policy (the always-verify
        // path is never weakened); a key only the registry offers is an
        // UNPINNED publisher, which the policy treats like an unsigned source.
        // The fetched artifact is staged into a temp dir, then materialized
        // into the store over the exact same add-from-file path a local
        // `--from` uses.
        let trust_root =
            TrustRoot::load(paths).context("failed to load the publisher trust root")?;
        let registry = Registry::with_trust_root(market_root, trust_root);
        let version = registry.resolve_version(&name, reference.version.as_deref())?;
        let temp = tempfile::tempdir().context("failed to create Marketplace staging dir")?;
        let verified =
            registry.fetch_verified(&name, &version, temp.path()).with_context(|| {
                format!(
                    "failed to fetch+verify '{name}@{version}' from {}",
                    market_root.display()
                )
            })?;
        let trust_warning = match verified.publisher_trust() {
            PublisherTrust::FirstParty | PublisherTrust::Pinned(_) => {
                policy.enforce(true, &name)?
            }
            PublisherTrust::Unpinned(decision) => {
                let warning = policy.enforce_unpinned(&name, decision)?;
                // #634: privileged capabilities need a pinned publisher or a
                // person's yes for this exact key, whatever the policy says.
                // `warn` and `allow` let an unpinned key through unasked only
                // for an Extension that requests nothing privileged. Asked
                // here, before anything is written.
                if verified.manifest().is_privileged()
                    && approvals.unpinned_publisher.as_deref()
                        != Some(decision.fingerprint.as_str())
                {
                    return Err(InstallApprovalNeeded::NeedsUnpinnedPublisherApproval {
                        name: name.clone(),
                        decision: decision.clone(),
                    }
                    .into());
                }
                warning
            }
        };
        // The check and the write that it allows happen under the
        // Extension's write lock, so no other writer replaces the installed
        // tree between them.
        let _lock = lock_extension(&name)?;
        check_install_continuity(&name, &verified, approvals)?;
        let staged = add_from_file(&name, temp.path())?;

        // D3: record the publisher provenance — the account and key whose
        // signature verified, binding the exact installed bytes, and how the
        // trust root classified the key. The launch trust tier keeps only a
        // first-party install first-party; the site-pack gate counts only a
        // first-party or pinned install as signed.
        record_provenance(
            &name,
            &ExtensionProvenance::from_verified(InstallSource::Marketplace, &verified),
        )?;

        // D4: propagate the source registry's revocations FOR THIS EXTRA NAME
        // into the LOCAL launch revocation list (`$AH_HOME/extras/revocations.toml`,
        // the file `resolve_launch_extras` consults). A Marketplace publisher who
        // revokes a version is then refused at launch too, without a separate
        // local `ah extensions revoke`. Scoped to the installed name so an install of
        // one Extension never imports revocations for unrelated Extensions; de-duplicating
        // and non-clobbering so a re-install adds no duplicate and a local
        // `ah extensions revoke` entry always survives. `fetch_verified` already
        // refused the *installed* version if it was revoked, so this carries the
        // registry's revocations for that name's OTHER (sibling) versions.
        let registry_revocations = registry.revocations().with_context(|| {
            format!(
                "failed to read revocation list of registry {}",
                market_root.display()
            )
        })?;
        RevocationList::merge_entries_for_name(
            &extensions_store_root(),
            &registry_revocations,
            &name,
        )
        .context("failed to propagate registry revocations to the local launch revocation list")?;

        (staged, trust_warning)
    } else {
        bail!(
            "no install source: provide `--from <path>` to install '{spec}' from a local source, \
             or `--marketplace <dir>` to fetch+verify a signed, versioned Extension from a registry \
             (both reduce to the same add-from-file path)."
        );
    };

    let warning = floor_warning(scope, staged.is_privileged(), &name);
    let default = write_extras_default(scope, paths, spec, true)?;
    Ok(MutationOutcome {
        default,
        floor_warning: warning,
        trust_warning,
    })
}

/// Where a publish lands, and whether the outward `publication.approve` gate
/// applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishTarget {
    /// The outward Extensions Marketplace — gated by `publication.approve`.
    Outward,
    /// The org-internal `.ah/org/extensions` set — no outward grant required
    /// (per the spec, editing `.ah/org/` is `org.change`, not
    /// `publication.approve`).
    OrgInternal,
}

impl PublishTarget {
    /// The audit label for this target.
    fn label(self) -> &'static str {
        match self {
            PublishTarget::Outward => "outward",
            PublishTarget::OrgInternal => "org-internal",
        }
    }
}

/// A denied publish — an authorization failure the caller can match on.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// The requester lacks `publication.approve` for an outward publish.
    #[error(
        "outward publish of Extension '{name}' denied: requester '{requester}' (roles: [{roles}]) \
         lacks the `{PUBLICATION_GRANT}` grant"
    )]
    NotAuthorized {
        /// The Extension name that was to be published.
        name: String,
        /// The requesting person id.
        requester: String,
        /// The requester's role ids, comma-joined.
        roles: String,
    },
    /// The Extension declares site packs, which enter the organization's set
    /// or a Marketplace only through a person's approval of their exact
    /// version.
    #[error(
        "Extension '{name}' declares site packs: promote it with `ah extensions site-pack \
         promote` or publish it with `ah extensions site-pack publish`, which wait for a \
         person's approval of the exact pack version"
    )]
    SitePackNeedsApproval {
        /// The Extension name.
        name: String,
    },
}

/// A publish request: what to publish, where, who is asking, and with which
/// grant source + signing key. The requester + grant source are explicit so a
/// caller (or test) can drive authorized and unauthorized cases deterministically.
pub struct PublishRequest<'a> {
    /// The Extension source directory to publish.
    pub path: &'a Path,
    /// The registry root to publish into (a Marketplace mirror dir for
    /// `Outward`, or a `.ah/org/extensions` dir for `OrgInternal`).
    pub registry_root: &'a Path,
    /// Whether this is an outward (gated) or org-internal (ungated) publish.
    pub target: PublishTarget,
    /// The requesting person id (resolved against `org`).
    pub requester: &'a str,
    /// The grant source resolving the requester's grants.
    pub org: &'a OrgContext,
    /// The publisher signing identity.
    pub publisher: &'a PublisherIdentity,
}

/// The result of a successful publish.
#[derive(Debug, Clone)]
pub struct PublishOutcome {
    /// The signed version identity `(name, version, content_hash)`.
    pub version_identity: VersionIdentity,
    /// The `<root>/<name>/<version>/` directory the artifact was written to.
    pub artifact_dir: PathBuf,
    /// The publish target label (`outward` | `org-internal`).
    pub target: &'static str,
}

/// Publish an Extension: validate it, enforce the `publication.approve` gate on an
/// outward publish (org-internal publishes are ungated), sign its version
/// identity, and write the signed, versioned, content-addressed artifact. Every
/// decision — allowed or denied — is recorded to `audit`.
pub fn publish_extra(req: PublishRequest, audit: &dyn PublishAuditSink) -> Result<PublishOutcome> {
    // Validate the Extension up front so a malformed tree fails before any gate/audit.
    let extra = load_extension(req.path)
        .with_context(|| format!("failed to load Extension from {}", req.path.display()))?;
    let name = extra.manifest.name.clone();
    let roles = req.org.roles_of(req.requester);

    // A site pack's code runs in a credentialed browser, and an Extension in
    // the organization's set or a Marketplace registry counts as signed there
    // (SITE-AREQ3). So neither target takes one through this path, whose
    // org-internal publish is ungated and whose outward grant check trusts the
    // requester's own claim: a pack enters either only through the person's
    // approval of its exact version (`ah extensions site-pack promote|publish`,
    // `specs/Extensions.md` § "Promotion and publication").
    if !extra.manifest.site_packs.is_empty() {
        audit.record(&audit_record(
            PublishDecision::Denied,
            req.requester,
            &roles,
            None,
            req.target,
            &name,
        ));
        return Err(PublishError::SitePackNeedsApproval { name }.into());
    }

    // Enforce the outward gate. Org-internal publishes are not gated by
    // `publication.approve` (they modify `.ah/org/`, which is `org.change`).
    if req.target == PublishTarget::Outward && !req.org.has_grant(req.requester, PUBLICATION_GRANT)
    {
        audit.record(&audit_record(
            PublishDecision::Denied,
            req.requester,
            &roles,
            Some(PUBLICATION_GRANT),
            req.target,
            &name,
        ));
        return Err(PublishError::NotAuthorized {
            name,
            requester: req.requester.to_string(),
            roles: roles.join(", "),
        }
        .into());
    }

    let registry = Registry::new(req.registry_root);
    let artifact = registry
        .publish(&extra, req.path, req.publisher)
        .with_context(|| format!("failed to publish Extension '{name}'"))?;

    let grant = match req.target {
        PublishTarget::Outward => Some(PUBLICATION_GRANT),
        PublishTarget::OrgInternal => None,
    };
    audit.record(&audit_record(
        PublishDecision::Allowed,
        req.requester,
        &roles,
        grant,
        req.target,
        &artifact.identity.to_string(),
    ));

    Ok(PublishOutcome {
        version_identity: artifact.identity,
        artifact_dir: artifact.artifact_dir,
        target: req.target.label(),
    })
}

/// Build a publish audit record with the current timestamp.
fn audit_record(
    decision: PublishDecision,
    requester: &str,
    roles: &[String],
    grant: Option<&str>,
    target: PublishTarget,
    extra: &str,
) -> PublishAuditRecord {
    PublishAuditRecord {
        timestamp: chrono::Utc::now().to_rfc3339(),
        decision,
        requester: requester.to_string(),
        roles: roles.to_vec(),
        grant: grant.map(|g| g.to_string()),
        target: target.label().to_string(),
        extra: extra.to_string(),
    }
}

/// Type alias for `McpServerAudit` under the `Extension` terminology.
pub type ExtensionMcpSummary = McpServerAudit;
/// Type alias for `CredentialAudit` under the `Extension` terminology.
pub type ExtensionCredentialSummary = CredentialAudit;

/// Alias for `installed_extensions`.
pub use installed_extensions as list_installed;

#[cfg(test)]
mod tests {
    use super::*;

    /// Self-Hosted-Fleet M9: `ah extensions add/remove` edit `[extensions] default`
    /// as a format-preserving patch through the compare-and-swap writer.
    /// Comments and unrelated keys survive, and an edit made in an editor inside
    /// the race window is kept rather than overwritten.
    #[test]
    fn test_extras_default_write_keeps_comments_and_a_concurrent_edit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = dir.path().join("config.toml");
        std::fs::write(
            &user,
            "# mine\nui = \"tui\" # keep\n\n# my extras\n[extensions]\ndefault = [\"alpha\"]\n",
        )
        .unwrap();
        let paths = Paths {
            system: dir.path().join("system.toml"),
            user: user.clone(),
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        let added = config_core::writer::test_hooks::with_external_edit_before_publish(
            |target| {
                let mut text = std::fs::read_to_string(target).unwrap();
                text.push_str("\n# from an editor\n[editor]\ntheirs = true\n");
                std::fs::write(target, text).unwrap();
            },
            || write_extras_default(ExtensionsScope::User, &paths, "beta@1.0.0", true),
        )
        .expect("add");
        assert_eq!(added, vec!["alpha".to_string(), "beta@1.0.0".to_string()]);

        let removed =
            write_extras_default(ExtensionsScope::User, &paths, "alpha", false).expect("remove");
        assert_eq!(removed, vec!["beta@1.0.0".to_string()]);
        let emptied = write_extras_default(ExtensionsScope::User, &paths, "beta", false)
            .expect("remove last");
        assert!(emptied.is_empty());

        let text = std::fs::read_to_string(&user).unwrap();
        for kept in [
            "# mine",
            "ui = \"tui\" # keep",
            "# my extras",
            "# from an editor",
            "theirs = true",
        ] {
            assert!(text.contains(kept), "lost `{kept}`:\n{text}");
        }
        assert!(
            !text.contains("default"),
            "an emptied list is removed, not `[]`:\n{text}"
        );
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    fn paths_in(dir: &std::path::Path) -> Paths {
        Paths {
            system: dir.join("system.toml"),
            user: dir.join("user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        }
    }

    /// `ah extensions add|remove` refuse an `[extensions] default` edit a pin
    /// below the target scope covers — a pin on the `[extensions]` table or on
    /// `extensions.default` itself — naming the pin, and write nothing; with no
    /// pin the edit is written. Before, the edit was written and reported done
    /// although the merge discarded it. (After upstream retired `[extras]` the
    /// check still named `extras.default`, which neither pin covers.)
    #[test]
    fn an_extensions_default_edit_under_a_lower_pin_is_refused_and_not_written() {
        for pinned in ["extensions", "extensions.default"] {
            let dir = tempfile::tempdir().expect("tempdir");
            let paths = paths_in(dir.path());
            std::fs::write(&paths.system, format!("enforced = [\"{pinned}\"]\n"))
                .expect("write system");

            let error =
                write_extras_default(ExtensionsScope::User, &paths, "figma-wireframing", true)
                    .expect_err("refused under the pin");
            assert_eq!(
                error.to_string(),
                format!(
                    "Cannot set 'extensions.default' in user scope: it is enforced by the system \
                     scope's pin on '{pinned}', which a user value cannot override"
                )
            );
            assert!(
                !paths.user.exists(),
                "nothing is written under the pin on {pinned}"
            );

            std::fs::write(&paths.system, "").expect("clear system");
            let default =
                write_extras_default(ExtensionsScope::User, &paths, "figma-wireframing", true)
                    .expect("written without a pin");
            assert_eq!(default, ["figma-wireframing"]);
            assert!(
                std::fs::read_to_string(&paths.user)
                    .expect("user file")
                    .contains("figma-wireframing")
            );
        }
    }
}
