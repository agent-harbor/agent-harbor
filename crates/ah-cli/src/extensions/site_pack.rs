// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah extensions site-pack promote|publish|history`: a workspace's site
//! pack leaves the workspace only after a person approved its exact version
//! (`specs/Extensions.md` § "Promotion and publication", SITE-AREQ2;
//! milestone SP2 of `milestones/2026-11-17-Site-Packs.milestones.org`).
//!
//! - `promote <DIR>` adds the Extension at `<DIR>` (an agent-written pack in
//!   the workspace's `tools/`) to the organization's set
//!   (`<workspace>/.ah/org/extensions`) once a person holding `org.change`
//!   approved each pack's exact version for that set. Until then it raises
//!   the approval requests (or names the pending ones), writes nothing and
//!   exits non-zero.
//! - `publish <DIR> --marketplace <REGISTRY>` sends it outward once its
//!   version is in the organization's set with an approved promotion and a
//!   person holding `publication.approve` approved each pack's exact version
//!   for that target.
//! - `history <EXTENSION>` prints the organization's version history of the
//!   Extension's packs: every promoted version, its hash and its approval.
//!
//! Like `ah browser run-script --pack`, the gates read and raise approval
//! requests in the daemon's database (`ah_rest_server::handlers::
//! site_pack_approvals`); a person decides them in the inbox or through
//! `POST /api/v1/approval-requests/{id}/decision`.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use clap::Subcommand;
use serde_json::json;

use ah_extensions::PublisherIdentity;
use ah_extensions::site_pack_promotion::{CapturedSitePacks, OrgSitePackSet, RegistryPublisher};
use ah_rest_server::handlers::site_pack_approvals::{
    SitePackChange, SitePackChangeRefusal, promote_site_packs, publish_site_packs,
};

/// `ah extensions site-pack <SUBCOMMAND>`.
#[derive(Debug, Clone, Subcommand)]
pub enum SitePackCommands {
    /// Promote a workspace's site-pack Extension to the organization's set
    /// (`.ah/org/extensions`) once a person holding `org.change` approved each
    /// pack's exact version. Without that approval it raises the request,
    /// writes nothing and exits non-zero; run it again once approved.
    Promote {
        /// The Extension directory (for example `tools/shop-tools`).
        path: PathBuf,
        /// The organization's set (default: `<workspace>/.ah/org/extensions`).
        #[arg(long)]
        org_set: Option<PathBuf>,
        /// The publisher account that signs the set's artifact (default: the
        /// OS user).
        #[arg(long = "as")]
        publisher: Option<String>,
    },
    /// Publish a site-pack Extension outward to a Marketplace registry once
    /// its exact version is in the organization's set with an approved
    /// promotion and a person holding `publication.approve` approved it for
    /// that registry. Without that it raises the request, sends nothing and
    /// exits non-zero.
    Publish {
        /// The Extension directory.
        path: PathBuf,
        /// The outward registry root (a Marketplace mirror directory).
        #[arg(long)]
        marketplace: PathBuf,
        /// The organization's set whose approved promotion counts as the
        /// review (default: `<workspace>/.ah/org/extensions`).
        #[arg(long)]
        org_set: Option<PathBuf>,
        /// The publisher account that signs the artifact (default: the OS
        /// user).
        #[arg(long = "as")]
        publisher: Option<String>,
    },
    /// Show the organization's version history of an Extension's site packs.
    History {
        /// The Extension's name.
        extension: String,
        /// The organization's set (default: `<workspace>/.ah/org/extensions`).
        #[arg(long)]
        org_set: Option<PathBuf>,
    },
}

/// Who asks, for the approval request and the audit log: the agent session
/// the command runs in, else the person at the terminal.
fn requester() -> String {
    match std::env::var("AH_SESSION_ID").ok().filter(|id| !id.trim().is_empty()) {
        Some(session) => format!("session:{session}"),
        None => "ah extensions site-pack (person at the terminal)".to_string(),
    }
}

fn publisher_identity(publisher: Option<String>) -> Result<PublisherIdentity> {
    let id = publisher
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "local-developer".to_string()));
    PublisherIdentity::load_or_create(&ah_extensions::extensions_store_root(), id)
}

/// The daemon's database and the organization, as the run gate opens them.
async fn daemon_database() -> Result<(ah_local_db::Database, ah_local_db::TenantContext)> {
    let path = crate::browser_handoff::handoff_database_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let database =
        ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
            .await
            .map_err(|error| anyhow!("opening the daemon database {}: {error}", path.display()))?;
    let org = crate::browser_handoff::handoff_org_id();
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(&org)
            .map_err(|error| anyhow!("the organization id: {error}"))?,
    );
    Ok((database, tenant))
}

fn org_set(repo_root: &Path, explicit: Option<PathBuf>) -> OrgSitePackSet {
    match explicit {
        Some(root) => OrgSitePackSet::new(root),
        None => OrgSitePackSet::for_workspace(repo_root),
    }
}

fn refused(refusal: SitePackChangeRefusal, json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "status": "refused",
                "code": refusal.code,
                "message": refusal.message,
                "approvalRequests": refusal.requests,
            }))?
        );
    }
    bail!("{refusal}")
}

impl SitePackCommands {
    /// Run the command; `repo_root` is the workspace (where `.ah/org/` lives).
    pub async fn run(self, repo_root: &Path, json: bool) -> Result<()> {
        match self {
            SitePackCommands::Promote {
                path,
                org_set: explicit,
                publisher,
            } => {
                let captured = CapturedSitePacks::capture(&path)
                    .with_context(|| format!("loading the site packs of {}", path.display()))?;
                let set = org_set(repo_root, explicit);
                let publisher = publisher_identity(publisher)?;
                let (database, tenant) = daemon_database().await?;
                let change = promote_site_packs(
                    &database,
                    &tenant,
                    &captured,
                    &set,
                    &publisher,
                    &requester(),
                )
                .await
                .map_err(|error| anyhow!("{error}"))?;
                let promotion = match change {
                    SitePackChange::Done(promotion) => promotion,
                    SitePackChange::Refused(refusal) => return refused(refusal, json),
                };
                let status = if promotion.already_present {
                    "already-present"
                } else {
                    "promoted"
                };
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "status": status,
                            "versionIdentity": promotion.version_identity.to_string(),
                            "artifactDir": promotion.artifact_dir.display().to_string(),
                            "history": promotion.history,
                        }))?
                    );
                } else {
                    println!(
                        "{} {} the organization's set at {}",
                        promotion.version_identity,
                        if promotion.already_present {
                            "is already in"
                        } else {
                            "was added to"
                        },
                        set.root().display()
                    );
                    print_history(&promotion.history);
                }
                Ok(())
            }
            SitePackCommands::Publish {
                path,
                marketplace,
                org_set: explicit,
                publisher,
            } => {
                let captured = CapturedSitePacks::capture(&path)
                    .with_context(|| format!("loading the site packs of {}", path.display()))?;
                let set = org_set(repo_root, explicit);
                let target = RegistryPublisher::new(marketplace, publisher_identity(publisher)?);
                let (database, tenant) = daemon_database().await?;
                let change =
                    publish_site_packs(&database, &tenant, &captured, &set, &target, &requester())
                        .await
                        .map_err(|error| anyhow!("{error}"))?;
                let publication = match change {
                    SitePackChange::Done(publication) => publication,
                    SitePackChange::Refused(refusal) => return refused(refusal, json),
                };
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "status": "published",
                            "target": publication.target,
                            "versionIdentity": publication.version_identity,
                            "location": publication.location,
                        }))?
                    );
                } else {
                    println!(
                        "Published {} to {}",
                        publication.version_identity, publication.target
                    );
                    if let Some(location) = &publication.location {
                        println!("  artifact: {location}");
                    }
                }
                Ok(())
            }
            SitePackCommands::History {
                extension,
                org_set: explicit,
            } => {
                let history = org_set(repo_root, explicit).history(&extension)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&history)?);
                } else if history.is_empty() {
                    println!("The organization's set holds no site-pack version of '{extension}'.");
                } else {
                    print_history(&history);
                }
                Ok(())
            }
        }
    }
}

fn print_history(history: &[ah_extensions::site_pack_promotion::SitePackVersionRecord]) {
    for record in history {
        println!(
            "  {}@{} {} {} approved by {} (request {}) at {}",
            record.extension,
            record.version,
            record.pack,
            record.pack_hash,
            record.approved_by,
            record.approval_request,
            record.promoted_at
        );
    }
}
