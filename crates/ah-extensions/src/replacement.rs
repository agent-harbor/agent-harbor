// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one decision every path that writes an Extension makes before it writes
//! anything: may this caller write this Extension at all, and does the incoming
//! release continue the one already installed?
//!
//! Two front ends write an installed Extension. The EX18 update path
//! ([`crate::update_policy::evaluate_update`], reached through
//! [`crate::update::plan_update`]) refused a publisher change and a release
//! that is not strictly newer, while an install over an installed Extension
//! compared neither. [`check_replacement`] is the single definition of both
//! refusals; `evaluate_update` reports its result as update blockers, and an
//! install path calls it directly before its first write, so the two paths
//! cannot drift apart again.
//!
//! # What it decides
//!
//! 1. **Authority**: an [`InstallerRole`] against an [`InstallScope`]. A
//!    platform administrator may write any Extension. A tenant administrator
//!    may write only an Extension scoped to its own tenant, never a shared
//!    one: one installed tree that serves every tenant is replaced for all of
//!    them at once, so no single tenant's administrator may swap it or roll it
//!    back. Authority is decided **first**, so a caller who may not write the
//!    Extension learns nothing about what is installed from the refusal.
//! 2. **Continuity**, when an Extension is installed. Each failure is one
//!    typed [`ContinuityBreak`], and every one that applies is reported:
//!    - the incoming artifact names the same Extension;
//!    - it is signed by the same publisher account with the same key
//!      ("Changing publisher identity always requires manual approval");
//!    - it does not reuse the installed version for different bytes;
//!    - it is strictly newer ("Downgrades are manual unless an administrator
//!      invokes a separately audited rollback"). An order that could not be
//!      established is refused like a downgrade, never treated as newer.
//!
//! # What it does not decide
//!
//! The specification names no mechanism that authorizes a publisher transfer
//! or a rollback: no statement signed by the previous key, no audited rollback
//! command, no override flag. So nothing here waives either refusal. Changing
//! an Extension's publisher means removing the installed Extension and
//! installing the other publisher's artifact as a first install, which the
//! authority rule still governs.
//!
//! Every input is trusted. The caller authenticates the role, derives the
//! scope from where the write lands, rebuilds `installed` from the durable
//! install record ([`crate::update::installed_revision`]) and derives
//! `incoming` from the verified artifact's own bytes
//! ([`crate::market::VerifiedArtifact::revision_snapshot`]). Nothing here
//! writes, and a permitted decision is not an installation token: the install
//! transaction revalidates before it commits.
//!
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#per-plugin-update-authorization).

use std::fmt;

use crate::update_policy::{ExtensionRevision, ReleaseRelation};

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

/// Everything [`check_replacement`] reads.
#[derive(Clone, Copy, Debug)]
pub struct ReplacementRequest<'a> {
    /// Who is writing, as the management plane authenticated them.
    pub role: InstallerRole<'a>,
    /// Whose Extension the write changes.
    pub scope: InstallScope<'a>,
    /// What is installed now, rebuilt from the durable install record, or
    /// `None` when nothing is installed under the incoming name.
    pub installed: Option<&'a ExtensionRevision>,
    /// The verified candidate, derived from the artifact's own bytes.
    pub incoming: &'a ExtensionRevision,
    /// How `incoming`'s release orders against `installed`'s, as the trusted
    /// version selection established it; [`ReleaseRelation::between`] derives
    /// it from the two declared versions. Not read for a first install.
    pub release: ReleaseRelation,
}

/// What a permitted write is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replacement {
    /// Nothing is installed under the incoming name.
    FirstInstall,
    /// The incoming artifact is the installed one, byte for byte.
    AlreadyInstalled,
    /// A strictly newer release of the same Extension, signed by the same
    /// publisher account with the same key.
    Upgrade,
}

/// One way an incoming release fails to continue the installed one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinuityBreak {
    /// The incoming artifact is a different Extension.
    ExtensionChanged {
        /// The installed Extension's name.
        installed: String,
        /// The name the incoming artifact carries.
        incoming: String,
    },
    /// The incoming artifact is signed by a different publisher account or
    /// with a different key. An existing installation never follows either.
    PublisherChanged {
        /// The account that signed the installed revision.
        installed_account: String,
        /// The key that signed the installed revision.
        installed_key: String,
        /// The account that signed the incoming artifact.
        incoming_account: String,
        /// The key that signed the incoming artifact.
        incoming_key: String,
    },
    /// Different bytes reuse the installed version. Published versions are
    /// immutable, so this is a trust failure rather than a release.
    ImmutableVersionChanged {
        /// The version both artifacts claim.
        version: String,
    },
    /// The incoming release is not strictly newer: it is older
    /// ([`ReleaseRelation::Downgrade`]) or no order between the two could be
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
                "the publisher changed from '{installed_account}' (key {installed_key}) to \
                 '{incoming_account}' (key {incoming_key})"
            ),
            Self::ImmutableVersionChanged { version } => {
                write!(f, "different bytes reuse the installed version {version}")
            }
            Self::ReleaseOrdering(ReleaseRelation::Downgrade) => {
                f.write_str("the incoming release is older than the installed one")
            }
            Self::ReleaseOrdering(relation) => write!(
                f,
                "the incoming release is not newer than the installed one ({relation:?})"
            ),
        }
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
    /// The incoming release does not continue the installed one. A server
    /// reports this as `409 Conflict`: the request conflicts with what is
    /// installed, and the Extension stays at its installed version.
    #[error(
        "'{extension}' stays at {installed_version}; {incoming_version} cannot replace it: {}",
        Self::list(.breaks)
    )]
    Discontinuous {
        /// The installed Extension.
        extension: String,
        /// The version it stays at.
        installed_version: String,
        /// The refused incoming version.
        incoming_version: String,
        /// Every break that applies, never empty, in a fixed order.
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

    fn list(breaks: &[ContinuityBreak]) -> String {
        breaks.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
    }
}

/// Decide whether `request.role` may write `request.incoming` over what is
/// installed. Call it before the first write of every install and update.
///
/// Authority is decided first and is total: a refused caller gets
/// [`ReplacementError::Forbidden`] whatever is installed. Then, when something
/// is installed, every [`ContinuityBreak`] that applies is reported together in
/// [`ReplacementError::Discontinuous`], in a fixed order (Extension, publisher,
/// immutable version, release order), so a caller can name every reason the
/// Extension stays where it is.
pub fn check_replacement(
    request: &ReplacementRequest<'_>,
) -> Result<Replacement, ReplacementError> {
    authorize(request.role, request.scope)?;
    let Some(installed) = request.installed else {
        return Ok(Replacement::FirstInstall);
    };
    let incoming = request.incoming;
    if installed == incoming {
        return Ok(Replacement::AlreadyInstalled);
    }
    let breaks = continuity_breaks(installed, incoming, request.release);
    if breaks.is_empty() {
        return Ok(Replacement::Upgrade);
    }
    Err(ReplacementError::Discontinuous {
        extension: installed.identity().extra().to_string(),
        installed_version: installed.version().to_string(),
        incoming_version: incoming.version().to_string(),
        breaks,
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

/// Every way `incoming` fails to continue `installed`, which must differ.
fn continuity_breaks(
    installed: &ExtensionRevision,
    incoming: &ExtensionRevision,
    release: ReleaseRelation,
) -> Vec<ContinuityBreak> {
    let (before, after) = (installed.identity(), incoming.identity());
    let mut breaks = Vec::new();
    if before.extra() != after.extra() {
        breaks.push(ContinuityBreak::ExtensionChanged {
            installed: before.extra().to_string(),
            incoming: after.extra().to_string(),
        });
    }
    if before.publisher() != after.publisher() || before.publisher_key() != after.publisher_key() {
        breaks.push(ContinuityBreak::PublisherChanged {
            installed_account: before.publisher().to_string(),
            installed_key: before.publisher_key().to_string(),
            incoming_account: after.publisher().to_string(),
            incoming_key: after.publisher_key().to_string(),
        });
    }
    if installed.version() == incoming.version() {
        breaks.push(ContinuityBreak::ImmutableVersionChanged {
            version: installed.version().to_string(),
        });
    }
    if release != ReleaseRelation::Upgrade {
        breaks.push(ContinuityBreak::ReleaseOrdering(release));
    }
    breaks
}
