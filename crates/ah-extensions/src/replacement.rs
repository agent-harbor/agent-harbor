// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one rule every path that writes an installed Extension applies before it
//! writes anything: may this caller write this Extension at all, and does the
//! incoming release continue every copy already installed under its name?
//!
//! [`continuity_breaks`] is the rule (SEC-419, SEC-635). Every writer reaches it:
//!
//! - an update ([`crate::update_policy::evaluate_update`], through
//!   [`crate::update::plan_update`]) reports each break as an update blocker;
//! - an install from a registry, `ah extensions install … --from` and `ah
//!   extensions add --from` ([`crate::manage`]), and the install transaction
//!   the server and the update path use
//!   ([`crate::install::install_verified_extension`]), refuse each break with
//!   the [`crate::manage::InstallApprovalNeeded`] that names what a person must
//!   approve;
//! - a management plane acting for a tenant asks [`check_replacement`], which
//!   decides the caller's authority first.
//!
//! # The rule
//!
//! An incoming release continues an installed one when all of these hold, and
//! each that fails is one typed [`ContinuityBreak`]:
//!
//! 1. it names the same Extension;
//! 2. its publisher carries over: the same account signed it with the same key
//!    ([`crate::update_policy::publisher_continues`]: keys compare as hex,
//!    ignoring case), or neither copy is signed. A publisher the installed copy
//!    does not record never continues, so a signed release over an unsigned or
//!    pre-key install is a publisher change too ("Changing publisher identity
//!    always requires manual approval", `specs/Extensions.md` § Per-plugin
//!    update authorization);
//! 3. it does not go backwards: its version is the installed version (a
//!    reinstall of that release, whose bytes must then be the installed bytes
//!    wherever both are known: published versions are immutable), or a later
//!    one by SemVer 2.0.0 precedence ([`crate::version_order`]), so
//!    `1.0.0-rc.1` → `1.0.0` continues. An earlier release is a
//!    [`ReleaseRelation::Downgrade`]; a pair whose order cannot be established
//!    (a version that is not SemVer, an installed version that cannot be read,
//!    or two versions of equal precedence that differ only in build metadata)
//!    is [`ReleaseRelation::Unknown`] and refused like a downgrade, never taken
//!    for newer ("Downgrades are manual unless an administrator invokes a
//!    separately audited rollback").
//!
//! The order is always computed here from the two versions. Nothing a caller
//! supplies can turn a break into a continuation: an update's caller-supplied
//! [`ReleaseRelation`] can only hold an update back.
//!
//! # Authority
//!
//! [`check_replacement`] first decides an [`InstallerRole`] against an
//! [`InstallScope`]. A platform administrator may write any Extension. A tenant
//! administrator may write only an Extension scoped to its own tenant, never a
//! shared one: one installed tree that serves every tenant is replaced for all
//! of them at once, so no single tenant's administrator may swap it or roll it
//! back. Authority is decided before continuity, so a caller who may not write
//! the Extension learns nothing about what is installed from the refusal.
//!
//! # What waives a break
//!
//! Nothing here does. The specification's waiver is a person's explicit
//! approval, which [`crate::manage::InstallApprovals`] carries: the exact new
//! key for a publisher change, and a downgrade. Only a path that asks a person
//! honours one; [`check_replacement`] and an update honour none.
//!
//! Every input is trusted: the caller authenticates the role, derives the scope
//! from where the write lands, and reads the installed facts from the durable
//! records ([`ReleaseFacts::of_provenance`], an install record) and the
//! incoming ones from the verified artifact ([`ReleaseFacts::of_artifact`]).
//! Nothing here writes, and a permitted decision is not an installation token:
//! a writer holds the Extension's write lock ([`crate::store_lock`]) from its
//! check to its write.
//!
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#per-plugin-update-authorization).

use std::fmt;
use std::path::Path;

use crate::market::VerifiedArtifact;
use crate::provenance::ExtensionProvenance;
use crate::update_policy::{ExtensionRevision, ReleaseRelation, publisher_continues};
use crate::version_order;

/// The authenticated role of whoever installs or updates an Extension.
///
/// Derived by the management plane from an authenticated principal, never
/// from anything the request body claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallerRole<'a> {
    /// Administers the whole host and every tenant on it. The owner of a
    /// single-user installation holds this role: no other tenant shares what
    /// it installs.
    PlatformAdmin,
    /// Administers one tenant (an organization on a multi-tenant hub) and
    /// nothing beyond it.
    TenantAdmin {
        /// The tenant the caller administers.
        tenant: &'a str,
    },
}

/// Whose sessions the installed Extension's tree serves, and so whose
/// Extension a write changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallScope<'a> {
    /// One installed tree serves every tenant of the host.
    Shared,
    /// The installed tree serves only this tenant's sessions.
    Tenant {
        /// The tenant the Extension belongs to.
        tenant: &'a str,
    },
}

impl fmt::Display for InstallScope<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shared => f.write_str("a shared Extension"),
            Self::Tenant { tenant } => write!(f, "an Extension of tenant '{tenant}'"),
        }
    }
}

/// What is known of one release of an Extension: an installed copy, as its
/// records name it, or an incoming one. `None` is "not recorded" (an unsigned
/// copy has no publisher; an old record may lack the key), and the rule reads
/// it as unknown, never as a match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseFacts<'a> {
    /// The Extension name.
    pub extension: &'a str,
    /// The publisher account whose signature verified the release.
    pub publisher: Option<&'a str>,
    /// That publisher's key (hex).
    pub publisher_key: Option<&'a str>,
    /// The release's version.
    pub version: Option<&'a str>,
    /// The verified content hash of the release's bytes (hex): what the
    /// version identity `name@version+blake3:<hash>` names.
    pub content: Option<&'a str>,
}

impl<'a> ReleaseFacts<'a> {
    /// The facts of a complete revision snapshot
    /// ([`crate::market::VerifiedArtifact::revision_snapshot`], or an install
    /// record read back by [`crate::update::installed_revision`]).
    pub fn of_revision(revision: &'a ExtensionRevision) -> Self {
        let identity = revision.identity();
        Self {
            extension: identity.extra(),
            publisher: Some(identity.publisher()),
            publisher_key: Some(identity.publisher_key()),
            version: Some(revision.version()),
            content: Some(revision.artifact_digest()),
        }
    }

    /// The facts of a verified artifact: the account and key its signature
    /// verified against, its version and its content hash.
    pub fn of_artifact(artifact: &'a VerifiedArtifact) -> Self {
        Self {
            extension: &artifact.identity().name,
            publisher: Some(artifact.publisher_id()),
            publisher_key: Some(artifact.publisher_key()),
            version: Some(&artifact.identity().version),
            content: Some(artifact.revision()),
        }
    }

    /// The facts an installed tree's provenance sidecar records
    /// ([`ExtensionProvenance`]). `version` is the version to use when the
    /// sidecar records no version identity (an unsigned `--from` install
    /// records none): the installed manifest's own.
    pub fn of_provenance(
        extension: &'a str,
        provenance: Option<&'a ExtensionProvenance>,
        version: Option<&'a str>,
    ) -> Self {
        let identity = provenance
            .and_then(|provenance| provenance.version_identity.as_deref())
            .and_then(|identity| split_version_identity(extension, identity));
        Self {
            extension,
            publisher: provenance.and_then(|provenance| provenance.publisher_id.as_deref()),
            publisher_key: provenance.and_then(|provenance| provenance.publisher_key.as_deref()),
            version: identity.map(|(version, _)| version).or(version),
            content: identity.map(|(_, content)| content),
        }
    }
}

/// What an installed tree records of the release it holds: its provenance
/// sidecar, and its manifest's version when the sidecar records no version
/// identity. A tree with no readable sidecar records no publisher, so a signed
/// release never continues it silently.
pub(crate) struct InstalledTree {
    name: String,
    provenance: Option<ExtensionProvenance>,
    manifest_version: Option<String>,
}

impl InstalledTree {
    /// Read the tree installed for `name` at `dir`, or `None` when nothing is
    /// installed there.
    pub(crate) fn read(name: &str, dir: &Path) -> Option<Self> {
        if !dir.exists() {
            return None;
        }
        let provenance = ExtensionProvenance::load_from_store_dir(dir);
        let recorded = provenance
            .as_ref()
            .and_then(|provenance| provenance.version_identity.as_deref())
            .is_some_and(|identity| split_version_identity(name, identity).is_some());
        let manifest_version = if recorded {
            None
        } else {
            crate::load_extension(dir).ok().map(|installed| installed.manifest.version)
        };
        Some(Self {
            name: name.to_string(),
            provenance,
            manifest_version,
        })
    }

    /// The facts the continuity rule compares.
    pub(crate) fn facts(&self) -> ReleaseFacts<'_> {
        ReleaseFacts::of_provenance(
            &self.name,
            self.provenance.as_ref(),
            self.manifest_version.as_deref(),
        )
    }
}

/// The version and the content hash of a `name@version+blake3:<hash>` version
/// identity of `name`, or `None` when `identity` is not one. A version may
/// carry SemVer build metadata (`+…`), so the hash is split at the last
/// `+blake3:`.
pub fn split_version_identity<'a>(name: &str, identity: &'a str) -> Option<(&'a str, &'a str)> {
    identity.strip_prefix(name)?.strip_prefix('@')?.rsplit_once("+blake3:")
}

/// Everything [`check_replacement`] reads.
#[derive(Clone, Copy, Debug)]
pub struct ReplacementRequest<'a> {
    /// Who is writing, as the management plane authenticated them.
    pub role: InstallerRole<'a>,
    /// Whose Extension the write changes.
    pub scope: InstallScope<'a>,
    /// Every installed copy the write replaces and must continue: on a host
    /// that serves several tenants, each tenant's install record of the name
    /// and the installed tree itself (its provenance), whichever exist. Empty
    /// when nothing is installed under the incoming name.
    pub installed: &'a [ReleaseFacts<'a>],
    /// The verified candidate.
    pub incoming: ReleaseFacts<'a>,
}

/// What a permitted write is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replacement {
    /// Nothing is installed under the incoming name.
    FirstInstall,
    /// Every installed copy is the incoming release (same version, and the
    /// same bytes wherever both are known): a reinstall.
    SameRelease,
    /// A later release from the same publisher, for at least one copy.
    Upgrade,
}

/// One way an incoming release fails to continue an installed one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinuityBreak {
    /// The incoming artifact is a different Extension.
    ExtensionChanged {
        /// The installed Extension's name.
        installed: String,
        /// The name the incoming artifact carries.
        incoming: String,
    },
    /// The incoming release is signed by another publisher account or key, or
    /// one side records no publisher while the other does. An installed
    /// Extension never follows either without a person's approval.
    PublisherChanged {
        /// The account that signed the installed copy, if recorded.
        installed_account: Option<String>,
        /// The key that signed the installed copy, if recorded.
        installed_key: Option<String>,
        /// The account that signed the incoming release, if signed.
        incoming_account: Option<String>,
        /// The key that signed the incoming release, if signed.
        incoming_key: Option<String>,
    },
    /// Different bytes reuse the installed version. Published versions are
    /// immutable, so this is a trust failure rather than a release.
    ImmutableVersionChanged {
        /// The version both copies claim.
        version: String,
    },
    /// The incoming release goes backwards: it is older
    /// ([`ReleaseRelation::Downgrade`]), or no order between the two could be
    /// established ([`ReleaseRelation::Unknown`]).
    ReleaseOrdering(ReleaseRelation),
}

impl fmt::Display for ContinuityBreak {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExtensionChanged {
                installed,
                incoming,
            } => write!(
                f,
                "the incoming artifact is Extension '{incoming}', not '{installed}'"
            ),
            Self::PublisherChanged {
                installed_account,
                installed_key,
                incoming_account,
                incoming_key,
            } => write!(
                f,
                "the publisher changed from {} to {}",
                describe_publisher(installed_account.as_deref(), installed_key.as_deref()),
                describe_publisher(incoming_account.as_deref(), incoming_key.as_deref())
            ),
            Self::ImmutableVersionChanged { version } => {
                write!(f, "different bytes reuse the installed version {version}")
            }
            Self::ReleaseOrdering(ReleaseRelation::Downgrade) => {
                f.write_str("the incoming release is older than the installed one")
            }
            Self::ReleaseOrdering(_) => f.write_str(
                "the incoming release cannot be ordered after the installed one (a version that \
                 is not SemVer 2.0.0, or one of equal precedence)",
            ),
        }
    }
}

fn describe_publisher(account: Option<&str>, key: Option<&str>) -> String {
    match (account, key) {
        (Some(account), Some(key)) => format!("'{account}' (key {key})"),
        (Some(account), None) => format!("'{account}' (key not recorded)"),
        (None, _) => "no publisher (unsigned)".to_string(),
    }
}

/// Why a write is refused. Nothing was written either way.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReplacementError {
    /// The caller may not write this Extension at all. A server reports this
    /// as `403 Forbidden`.
    #[error(
        "the administrator of tenant '{caller_tenant}' may not install or update {}; only a \
         platform administrator may",
        Self::scope_label(.scope_tenant.as_deref())
    )]
    Forbidden {
        /// The tenant the caller administers.
        caller_tenant: String,
        /// The tenant the Extension belongs to, or `None` when it is shared.
        scope_tenant: Option<String>,
    },
    /// The incoming release does not continue an installed copy. A server
    /// reports this as `409 Conflict`: the request conflicts with what is
    /// installed, and the Extension stays at its installed release.
    #[error(
        "'{extension}' stays at {}; {} cannot replace it: {}",
        Self::version_label(.installed_version.as_deref(), "its installed release"),
        Self::version_label(.incoming_version.as_deref(), "the incoming release"),
        Self::list(.breaks)
    )]
    Discontinuous {
        /// The installed Extension.
        extension: String,
        /// The version of the copy the incoming release does not continue,
        /// if it can be read.
        installed_version: Option<String>,
        /// The refused incoming version.
        incoming_version: Option<String>,
        /// Every break that applies, never empty, in a fixed order
        /// (Extension, publisher, immutable version, release order).
        breaks: Vec<ContinuityBreak>,
    },
}

impl ReplacementError {
    fn scope_label(scope_tenant: Option<&str>) -> String {
        match scope_tenant {
            Some(tenant) => InstallScope::Tenant { tenant }.to_string(),
            None => InstallScope::Shared.to_string(),
        }
    }

    fn version_label(version: Option<&str>, otherwise: &str) -> String {
        version.map_or_else(|| otherwise.to_string(), str::to_string)
    }

    fn list(breaks: &[ContinuityBreak]) -> String {
        breaks.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
    }
}

/// Decide whether `request.role` may write `request.incoming` over every copy
/// installed under its name. Call it, holding the Extension's write lock,
/// before the first write of every install and update a management plane
/// performs for a caller.
///
/// Authority is decided first and is total: a refused caller gets
/// [`ReplacementError::Forbidden`] whatever is installed. Then each installed
/// copy is held to [`continuity_breaks`]; the first copy the incoming release
/// does not continue is reported with every break that applies to it.
pub fn check_replacement(
    request: &ReplacementRequest<'_>,
) -> Result<Replacement, ReplacementError> {
    authorize(request.role, request.scope)?;
    if request.installed.is_empty() {
        return Ok(Replacement::FirstInstall);
    }
    let incoming = &request.incoming;
    for installed in request.installed {
        let breaks = continuity_breaks(installed, incoming);
        if !breaks.is_empty() {
            return Err(ReplacementError::Discontinuous {
                extension: installed.extension.to_string(),
                installed_version: installed.version.map(str::to_string),
                incoming_version: incoming.version.map(str::to_string),
                breaks,
            });
        }
    }
    let same_release = request
        .installed
        .iter()
        .all(|installed| installed.version.is_some() && installed.version == incoming.version);
    Ok(if same_release {
        Replacement::SameRelease
    } else {
        Replacement::Upgrade
    })
}

/// A platform administrator may write anything; a tenant administrator only an
/// Extension of its own tenant. A tenant identifier is never empty, so an empty
/// one is refused rather than matched against another empty one.
fn authorize(role: InstallerRole<'_>, scope: InstallScope<'_>) -> Result<(), ReplacementError> {
    let InstallerRole::TenantAdmin { tenant } = role else {
        return Ok(());
    };
    match scope {
        InstallScope::Tenant { tenant: owner } if !tenant.is_empty() && tenant == owner => Ok(()),
        _ => Err(ReplacementError::Forbidden {
            caller_tenant: tenant.to_string(),
            scope_tenant: match scope {
                InstallScope::Shared => None,
                InstallScope::Tenant { tenant: owner } => Some(owner.to_string()),
            },
        }),
    }
}

/// The continuity rule: every way `incoming` fails to continue `installed`, in
/// a fixed order (Extension, publisher, immutable version, release order).
/// Empty when it continues it, which includes a reinstall of the installed
/// release. See the module documentation for the rule itself.
pub fn continuity_breaks(
    installed: &ReleaseFacts<'_>,
    incoming: &ReleaseFacts<'_>,
) -> Vec<ContinuityBreak> {
    let mut breaks = Vec::new();
    if installed.extension != incoming.extension {
        breaks.push(ContinuityBreak::ExtensionChanged {
            installed: installed.extension.to_string(),
            incoming: incoming.extension.to_string(),
        });
    }
    if !publisher_carries_over(installed, incoming) {
        breaks.push(ContinuityBreak::PublisherChanged {
            installed_account: installed.publisher.map(str::to_string),
            installed_key: installed.publisher_key.map(str::to_string),
            incoming_account: incoming.publisher.map(str::to_string),
            incoming_key: incoming.publisher_key.map(str::to_string),
        });
    }
    match (installed.version, incoming.version) {
        (Some(before), Some(after)) if before == after => {
            // A reinstall of the installed release: the same bytes, or a
            // trust failure. Unknown content (an unsigned copy) compares as
            // nothing, never as a difference.
            if let (Some(a), Some(b)) = (installed.content, incoming.content) {
                if !a.eq_ignore_ascii_case(b) {
                    breaks.push(ContinuityBreak::ImmutableVersionChanged {
                        version: before.to_string(),
                    });
                }
            }
        }
        (Some(before), Some(after)) => match version_order::release_relation(before, after) {
            ReleaseRelation::Upgrade => {}
            relation => breaks.push(ContinuityBreak::ReleaseOrdering(relation)),
        },
        // An installed version that cannot be read, or an incoming release
        // without one, has no order: refused like a downgrade.
        _ => breaks.push(ContinuityBreak::ReleaseOrdering(ReleaseRelation::Unknown)),
    }
    breaks
}

/// Rule 2: the same account with the same key, or no signature on either side.
fn publisher_carries_over(installed: &ReleaseFacts<'_>, incoming: &ReleaseFacts<'_>) -> bool {
    match (
        installed.publisher,
        installed.publisher_key,
        incoming.publisher,
        incoming.publisher_key,
    ) {
        (Some(before), Some(before_key), Some(after), Some(after_key)) => {
            publisher_continues(before, before_key, after, after_key)
        }
        (None, None, None, None) => true,
        _ => false,
    }
}
