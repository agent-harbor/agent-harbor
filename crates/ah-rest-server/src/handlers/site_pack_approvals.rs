// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A person's approval of an exact site-pack version (SITE-AREQ3 of
//! `specs/Extensions.md` § "Site packs").
//!
//! A site pack's scripts run as first-party code in a browser that holds the
//! site's login, so a pack that is not signed (an organization's or a
//! workspace's own) runs in a credentialed profile only after a person
//! approved that exact version. The approval is an ordinary approval request
//! (`handlers/approvals.rs`, APR-AREQ2): step kind `site_pack`, category
//! `org.change` ([`ah_rest_api_contract::SITE_PACK_APPROVAL_CATEGORY`]: admitting code into what
//! runs under the organization's logins, not `publication.approve`, which
//! publishing a pack outward needs), decided by a person holding that grant
//! through `POST /api/v1/approval-requests/{id}/decision` like any other
//! request, and never covered by a session capability
//! (`ApprovalStepKind::SitePack` covers no capability). Only this module
//! raises one: the REST create refuses a `site_pack` step.
//!
//! The request names the pack's **content hash** (`packHash`), which covers
//! the Extension's name and version, the pack's descriptor and the bytes of
//! its scripts (`ah_extensions::site_pack::site_pack_hash`). An approval
//! covers that hash and nothing else: a changed script or descriptor is a
//! new hash, finds no approval, and raises a new request.
//!
//! [`site_pack_approval`] is what `ah browser run-script --pack` calls, over
//! the daemon's own database (as `reserve_captcha_cover` is), outside every
//! agent sandbox: a person's `ah browser` at the terminal, or the daemon's
//! browser host for an agent session.
//!
//! **Promotion and publication (SITE-AREQ2, milestone SP2).** The same
//! machinery gates the two ways a workspace's pack leaves the workspace, each
//! with its own step kind and category ([`SitePackPurpose`]), so no approval
//! stands in for another:
//!
//! - [`promote_site_packs`] adds an Extension's packs to the organization's
//!   set (`.ah/org/extensions`) only after a person holding `org.change`
//!   approved each pack's exact version for that set (step kind
//!   `site_pack_promotion`, bound to the pack hash, the Extension's version
//!   identity and the set); the set keeps every earlier version and a
//!   history of the hashes and approvals
//!   (`ah_extensions::site_pack_promotion::OrgSitePackSet`).
//! - [`publish_site_packs`] sends an Extension outward through a pluggable
//!   [`SitePackPublisher`] only after the version was reviewed (its promotion
//!   approved and in the set) and a person holding `publication.approve`
//!   approved each pack's exact version for that target (step kind
//!   `site_pack_publication`, bound to the pack hash, the Extension's version
//!   identity and the target).
//!
//! Neither is decided by an agent or covered by a session capability, and the
//! REST create refuses both kinds (`handlers/approvals.rs`).

use ah_extensions::market::PublisherIdentity;
use ah_extensions::site_pack::{SitePackAuditRecord, append_site_pack_audit};
use ah_extensions::site_pack_promotion::{
    CapturedPack, CapturedSitePacks, OrgSetPresence, OrgSitePackSet, PackApproval,
    SitePackPromotion, SitePackPublication, SitePackPublisher,
};
use ah_local_db::{
    CreateApprovalRequestParams, LoginRequestFilter, LoginRequestRecord, LoginRequestStore,
    LoginStatus as DbStatus, RequestKind, TenantContext,
};
use ah_rest_api_contract::{
    ApprovalActorKind, ApprovalAuditEntry, ApprovalAuditEvent, ApprovalDetail, ApprovalDocument,
    ApprovalEvidence, ApprovalOutcome, ApprovalStep, ApprovalStepKind,
};

use super::approvals::{approval_document, is_past, now_timestamp, timestamp};
use crate::error::{ServerError, ServerResult};

/// How long a raised request waits for a person before it expires.
pub const SITE_PACK_APPROVAL_TTL: chrono::Duration = chrono::Duration::days(7);

/// The `details` labels a site-pack request carries.
pub const DETAIL_PACK: &str = "pack";
/// The pack's content hash, the value an approval is bound to.
pub const DETAIL_PACK_HASH: &str = "packHash";
/// The Extension's version identity (`name@version+blake3:<hash>`).
pub const DETAIL_EXTENSION: &str = "extension";
/// Where the pack came from (`unsigned` for every pack that needs approval).
pub const DETAIL_SOURCE: &str = "source";
/// One declared domain (one detail per domain).
pub const DETAIL_DOMAIN: &str = "domain";
/// One declared script, `name: path` (one detail per script).
pub const DETAIL_SCRIPT: &str = "script";
/// The site's default mode the pack declares (SITE-AREQ4).
pub const DETAIL_DEFAULT_MODE: &str = "defaultMode";
/// The terms posture the pack declares (SITE-AREQ4).
pub const DETAIL_TERMS_POSTURE: &str = "termsPosture";
/// How the pack's login is acquired.
pub const DETAIL_LOGIN: &str = "login";
/// The organization's set a promotion writes (`.ah/org/extensions`).
pub const DETAIL_ORG_SET: &str = "orgSet";
/// The outward target a publication sends to
/// (`SitePackPublisher::target`).
pub const DETAIL_TARGET: &str = "target";

/// The error code of a promotion or publication refused because a person has
/// not approved the pack's exact version for it.
pub const SITE_PACK_UNAPPROVED: &str = "SITE_PACK_UNAPPROVED";
/// The error code of a publication refused because the pack's exact version
/// has no approved promotion to the organization's set: nobody reviewed it
/// under `org.change` yet.
pub const SITE_PACK_UNREVIEWED: &str = "SITE_PACK_UNREVIEWED";
/// The error code of a promotion refused because the organization's set
/// already holds the Extension's version with other bytes.
pub const SITE_PACK_VERSION_CONFLICT: &str = "SITE_PACK_VERSION_CONFLICT";

/// What a person's approval of a pack version lets happen. Each purpose is
/// its own step kind and category, so no approval stands in for another
/// (`specs/Extensions.md` § "Promotion and publication").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SitePackPurpose<'a> {
    /// Run the version in a credentialed browser profile (SITE-AREQ3): step
    /// kind `site_pack`, category `org.change`, bound to the pack and its
    /// hash.
    Run,
    /// Add the version to the organization's set at `org_set`
    /// (SITE-AREQ2): step kind `site_pack_promotion`, category `org.change`,
    /// bound to the pack, its hash and the Extension's version identity.
    Promote {
        /// The set's root, shown to the person.
        org_set: &'a str,
    },
    /// Publish the version outward to `target` (SITE-AREQ2): step kind
    /// `site_pack_publication`, category `publication.approve`, bound to the
    /// pack, its hash, the Extension's version identity and the target.
    Publish {
        /// [`SitePackPublisher::target`].
        target: &'a str,
    },
}

impl SitePackPurpose<'_> {
    fn kind(self) -> ApprovalStepKind {
        match self {
            SitePackPurpose::Run => ApprovalStepKind::SitePack,
            SitePackPurpose::Promote { .. } => ApprovalStepKind::SitePackPromotion,
            SitePackPurpose::Publish { .. } => ApprovalStepKind::SitePackPublication,
        }
    }

    fn category(self) -> &'static str {
        self.kind()
            .gate_raised_category()
            .map(|category| category.as_str())
            .unwrap_or_default()
    }
}

/// The exact pack version a run needs approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePackSubject {
    /// `<extension>/<pack>`.
    pub pack: String,
    /// The pack's content hash.
    pub pack_hash: String,
    /// The Extension's version identity.
    pub extension_identity: String,
    /// Where the pack came from (an audit label).
    pub source: String,
    /// The declared (normalized) domains.
    pub domains: Vec<String>,
    /// The declared scripts as `(name, path)`.
    pub scripts: Vec<(String, String)>,
    /// The site's default mode.
    pub default_mode: String,
    /// The terms posture.
    pub terms_posture: String,
    /// The login method.
    pub login: String,
    /// The Extension's directory, so the person can read the scripts.
    pub location: String,
}

/// Whether a person approved the subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SitePackApproval {
    /// A person approved this exact version.
    Approved {
        /// The approval request.
        request_id: String,
        /// The person who approved it.
        decided_by: String,
    },
    /// A request for this exact version waits for a person.
    Pending {
        /// The waiting request.
        request_id: String,
    },
    /// No request existed (or every earlier one expired or was withdrawn), so
    /// this call raised one; it waits for a person.
    Raised {
        /// The new request.
        request_id: String,
    },
    /// A person rejected this exact version. No new request is raised for
    /// it: a changed pack is a new version and raises its own.
    Rejected {
        /// The rejected request.
        request_id: String,
        /// The person who rejected it.
        decided_by: String,
        /// Their reason.
        reason: Option<String>,
    },
}

fn detail(label: &str, value: impl Into<String>) -> ApprovalDetail {
    ApprovalDetail {
        label: label.to_string(),
        value: value.into(),
    }
}

/// Whether `document` is a site-pack request for exactly `subject` and
/// `purpose`. A run is bound to the pack and its hash (SP1); a promotion also
/// to the Extension's version identity, whose content address covers every
/// byte the set receives; a publication also to its target.
fn is_request_for(
    document: &ApprovalDocument,
    subject: &SitePackSubject,
    purpose: SitePackPurpose<'_>,
) -> bool {
    let value = |label: &str| {
        document
            .step
            .details
            .iter()
            .find(|detail| detail.label == label)
            .map(|detail| detail.value.as_str())
    };
    let bound = document.step.kind == purpose.kind()
        && document.category == purpose.category()
        && value(DETAIL_PACK) == Some(subject.pack.as_str())
        && value(DETAIL_PACK_HASH) == Some(subject.pack_hash.as_str());
    bound
        && match purpose {
            SitePackPurpose::Run => true,
            SitePackPurpose::Promote { org_set } => {
                value(DETAIL_EXTENSION) == Some(subject.extension_identity.as_str())
                    && value(DETAIL_ORG_SET) == Some(org_set)
            }
            SitePackPurpose::Publish { target } => {
                value(DETAIL_EXTENSION) == Some(subject.extension_identity.as_str())
                    && value(DETAIL_TARGET) == Some(target)
            }
        }
}

/// The step a request for `subject` and `purpose` carries.
fn subject_step(subject: &SitePackSubject, purpose: SitePackPurpose<'_>) -> ApprovalStep {
    let mut details = vec![
        detail(DETAIL_PACK, &subject.pack),
        detail(DETAIL_PACK_HASH, &subject.pack_hash),
        detail(DETAIL_EXTENSION, &subject.extension_identity),
        detail(DETAIL_SOURCE, &subject.source),
        detail(DETAIL_DEFAULT_MODE, &subject.default_mode),
        detail(DETAIL_TERMS_POSTURE, &subject.terms_posture),
        detail(DETAIL_LOGIN, &subject.login),
    ];
    let summary = match purpose {
        SitePackPurpose::Run => format!(
            "let site pack {} run in a credentialed browser profile (version {})",
            subject.pack, subject.extension_identity
        ),
        SitePackPurpose::Promote { org_set } => {
            details.push(detail(DETAIL_ORG_SET, org_set));
            format!(
                "add site pack {} to the organization's set (version {})",
                subject.pack, subject.extension_identity
            )
        }
        SitePackPurpose::Publish { target } => {
            details.push(detail(DETAIL_TARGET, target));
            format!(
                "publish site pack {} outward to {target} (version {})",
                subject.pack, subject.extension_identity
            )
        }
    };
    details.extend(subject.domains.iter().map(|domain| detail(DETAIL_DOMAIN, domain)));
    details.extend(
        subject
            .scripts
            .iter()
            .map(|(name, path)| detail(DETAIL_SCRIPT, format!("{name}: {path}"))),
    );
    ApprovalStep {
        kind: purpose.kind(),
        summary,
        counterparty: None,
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: None,
        details,
        site: subject.domains.first().cloned(),
        amount_minor: None,
        currency: None,
    }
}

/// Whether a person approved `subject` for a run; raise a request for a
/// person when none is approved, pending or rejected (module docs).
/// `requested_by` names who asked (an agent session, or the person at the
/// terminal), for the card and the audit trail.
pub async fn site_pack_approval(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    subject: &SitePackSubject,
    requested_by: &str,
) -> ServerResult<SitePackApproval> {
    site_pack_approval_for(
        database,
        tenant,
        subject,
        SitePackPurpose::Run,
        requested_by,
    )
    .await
}

/// [`site_pack_approval`] for any [`SitePackPurpose`]: the person's decision
/// on exactly this version for exactly this purpose, raising a request when
/// there is none.
pub async fn site_pack_approval_for(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    subject: &SitePackSubject,
    purpose: SitePackPurpose<'_>,
    requested_by: &str,
) -> ServerResult<SitePackApproval> {
    let store = LoginRequestStore::new(database, tenant);
    if let Some(found) = find_decision(&store, subject, purpose).await? {
        return Ok(found);
    }
    let record = raise(&store, subject, purpose, requested_by).await?;
    Ok(SitePackApproval::Raised {
        request_id: record.id.0.to_string(),
    })
}

/// The person's decision on `subject` for `purpose`, without raising
/// anything: `None` when no live request exists.
pub async fn find_site_pack_approval(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    subject: &SitePackSubject,
    purpose: SitePackPurpose<'_>,
) -> ServerResult<Option<SitePackApproval>> {
    find_decision(&LoginRequestStore::new(database, tenant), subject, purpose).await
}

async fn find_decision(
    store: &LoginRequestStore<'_>,
    subject: &SitePackSubject,
    purpose: SitePackPurpose<'_>,
) -> ServerResult<Option<SitePackApproval>> {
    let rows = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::Approval),
            ..Default::default()
        })
        .await?;
    let mut pending: Option<String> = None;
    let mut rejected: Option<SitePackApproval> = None;
    for row in &rows {
        let Ok(document) = approval_document(row) else {
            continue;
        };
        if !is_request_for(&document, subject, purpose) {
            continue;
        }
        let request_id = row.id.0.to_string();
        match (row.status, document.decision.as_ref()) {
            (DbStatus::Completed, Some(decision))
                if decision.outcome == ApprovalOutcome::Approved =>
            {
                return Ok(Some(SitePackApproval::Approved {
                    request_id,
                    decided_by: decision.decided_by.clone(),
                }));
            }
            (DbStatus::Completed, Some(decision)) => {
                // Rows are newest first: keep the most recent rejection.
                if rejected.is_none() {
                    rejected = Some(SitePackApproval::Rejected {
                        request_id,
                        decided_by: decision.decided_by.clone(),
                        reason: decision.reason.clone(),
                    });
                }
            }
            (DbStatus::Pending, _) if !is_past(row.expires_at.as_deref()) => {
                if pending.is_none() {
                    pending = Some(request_id);
                }
            }
            _ => {}
        }
    }
    if let Some(request_id) = pending {
        return Ok(Some(SitePackApproval::Pending { request_id }));
    }
    Ok(rejected)
}

async fn raise(
    store: &LoginRequestStore<'_>,
    subject: &SitePackSubject,
    purpose: SitePackPurpose<'_>,
    requested_by: &str,
) -> ServerResult<LoginRequestRecord> {
    let why = match purpose {
        SitePackPurpose::Run => "a run of",
        SitePackPurpose::Promote { .. } => "promoting to the organization's set",
        SitePackPurpose::Publish { .. } => "publishing outward",
    };
    let document = ApprovalDocument {
        category: purpose.category().to_string(),
        step: subject_step(subject, purpose),
        evidence: vec![ApprovalEvidence {
            kind: "site-pack".to_string(),
            label: format!("the scripts and descriptor of {}", subject.pack),
            reference: Some(subject.location.clone()),
            excerpt: None,
        }],
        requested_by: Some(requested_by.to_string()),
        surface: None,
        decision: None,
        covered_by: None,
        pending_grant: None,
        pending_policy: None,
        also_requires: Vec::new(),
        also_covered_by: Vec::new(),
        order: None,
        audit: vec![ApprovalAuditEntry {
            at: now_timestamp(),
            event: ApprovalAuditEvent::Raised,
            actor: Some(requested_by.to_string()),
            actor_kind: ApprovalActorKind::System,
            grant: None,
            detail: Some(format!(
                "{why} site pack {} needs a person's approval of version {}",
                subject.pack, subject.pack_hash
            )),
            policy_change: None,
        }],
    };
    let approval = serde_json::to_value(&document)
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let record = store
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::Approval,
            task_id: None,
            // No session is parked on it: the run that raised it has already
            // been refused, and the decision would otherwise be delivered to a
            // session that is not waiting.
            session_id: None,
            owner: Some(requested_by.to_string()),
            approval,
            expires_at: Some(timestamp(chrono::Utc::now() + SITE_PACK_APPROVAL_TTL)),
        })
        .await?;
    tracing::info!(
        target: "ah_audit",
        event = "site_pack_approval_raised",
        kind = ?purpose.kind(),
        pack = %subject.pack,
        pack_hash = %subject.pack_hash,
        request = %record.id.0,
        requested_by,
        "a site pack version waits for a person's approval"
    );
    Ok(record)
}

// =============================================================================
// Promotion to the organization's set and publication outward (SITE-AREQ2)
// =============================================================================

/// A promotion or publication that did not happen, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePackChangeRefusal {
    /// [`SITE_PACK_UNAPPROVED`], [`SITE_PACK_UNREVIEWED`] or
    /// [`SITE_PACK_VERSION_CONFLICT`].
    pub code: &'static str,
    /// What the caller is told, naming the requests a person must decide.
    pub message: String,
    /// The approval requests involved (raised, pending or rejected), one per
    /// pack that is not approved.
    pub requests: Vec<String>,
}

impl std::fmt::Display for SitePackChangeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// The outcome of [`promote_site_packs`] or [`publish_site_packs`].
#[derive(Debug, Clone)]
pub enum SitePackChange<T> {
    /// Done: the set or the target received the approved bytes.
    Done(T),
    /// Nothing was written or sent.
    Refused(SitePackChangeRefusal),
}

/// The subject of an approval of `pack` of `captured`.
pub fn site_pack_subject(captured: &CapturedSitePacks, pack: &CapturedPack) -> SitePackSubject {
    SitePackSubject {
        pack: captured.qualified_name(&pack.pack),
        pack_hash: pack.hash.clone(),
        extension_identity: captured.identity().to_string(),
        source: "workspace".to_string(),
        domains: pack.pack.normalized_domains(),
        scripts: pack
            .pack
            .scripts
            .iter()
            .map(|script| (script.name.clone(), script.path.clone()))
            .collect(),
        default_mode: pack.pack.effective_default_mode().as_str().to_string(),
        terms_posture: pack.pack.terms_posture.as_str().to_string(),
        login: pack.pack.login.as_str().to_string(),
        location: captured.source_dir().display().to_string(),
    }
}

fn audit_change(
    event: &str,
    captured: &CapturedSitePacks,
    pack: Option<&CapturedPack>,
    requested_by: &str,
    detail: String,
    approval_request: Option<String>,
) {
    append_site_pack_audit(&SitePackAuditRecord {
        timestamp: chrono::Utc::now().to_rfc3339(),
        event: event.to_string(),
        pack: match pack {
            Some(pack) => captured.qualified_name(&pack.pack),
            None => captured.name().to_string(),
        },
        pack_hash: pack.map(|pack| pack.hash.clone()),
        script: None,
        profile: String::new(),
        requested_by: requested_by.to_string(),
        detail,
        approval_request,
    });
}

/// Every pack's approval for `purpose`, raising a request for each pack that
/// has none: `Ok(approvals)` when every pack is approved, else the refusal.
async fn approvals_for(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    captured: &CapturedSitePacks,
    purpose: SitePackPurpose<'_>,
    requested_by: &str,
) -> ServerResult<Result<Vec<PackApproval>, SitePackChangeRefusal>> {
    let mut approvals = Vec::new();
    let mut waiting = Vec::new();
    let mut requests = Vec::new();
    for pack in captured.packs() {
        let subject = site_pack_subject(captured, pack);
        let decision =
            site_pack_approval_for(database, tenant, &subject, purpose, requested_by).await?;
        match decision {
            SitePackApproval::Approved {
                request_id,
                decided_by,
            } => approvals.push(PackApproval {
                pack: pack.pack.name.clone(),
                pack_hash: pack.hash.clone(),
                request_id,
                decided_by,
            }),
            SitePackApproval::Pending { request_id } => {
                waiting.push(format!(
                    "{} (version {}): approval request {request_id} waits",
                    subject.pack, subject.pack_hash
                ));
                requests.push(request_id);
            }
            SitePackApproval::Raised { request_id } => {
                waiting.push(format!(
                    "{} (version {}): approval request {request_id} was raised and waits",
                    subject.pack, subject.pack_hash
                ));
                requests.push(request_id);
            }
            SitePackApproval::Rejected {
                request_id,
                decided_by,
                reason,
            } => {
                waiting.push(format!(
                    "{} (version {}): rejected by {decided_by} (approval request \
                     {request_id}{}); a changed pack is a new version and asks again",
                    subject.pack,
                    subject.pack_hash,
                    reason.map(|reason| format!(": {reason}")).unwrap_or_default()
                ));
                requests.push(request_id);
            }
        }
    }
    if waiting.is_empty() {
        return Ok(Ok(approvals));
    }
    Ok(Err(SitePackChangeRefusal {
        code: SITE_PACK_UNAPPROVED,
        message: format!(
            "{} needs a person holding {} to approve each pack's exact version: {}",
            match purpose {
                SitePackPurpose::Run => "running the pack",
                SitePackPurpose::Promote { .. } => "promoting to the organization's set",
                SitePackPurpose::Publish { .. } => "publishing outward",
            },
            purpose.category(),
            waiting.join("; ")
        ),
        requests,
    }))
}

/// Promote the captured Extension's site packs to the organization's set
/// (SITE-AREQ2): only when a person holding `org.change` approved each
/// pack's exact version (pack hash and Extension version identity) for this
/// set. Without that it raises the requests (one per pack, reusing a pending
/// one) and writes nothing. A version the set already holds with other bytes
/// is refused before any request is raised: versions in the set are
/// immutable.
///
/// A run approval (step kind `site_pack`) does not count: approving a run in
/// one workspace is not approving the version for every workspace of the
/// organization, which installs a pack from its set as signed.
pub async fn promote_site_packs(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    captured: &CapturedSitePacks,
    org_set: &OrgSitePackSet,
    publisher: &PublisherIdentity,
    requested_by: &str,
) -> ServerResult<SitePackChange<SitePackPromotion>> {
    let set_label = org_set.label();
    if let Err(error) = org_set.presence(captured) {
        let message = format!("{error:#}");
        audit_change(
            "promotion_refused",
            captured,
            None,
            requested_by,
            format!("{SITE_PACK_VERSION_CONFLICT}: {message}"),
            None,
        );
        return Ok(SitePackChange::Refused(SitePackChangeRefusal {
            code: SITE_PACK_VERSION_CONFLICT,
            message,
            requests: Vec::new(),
        }));
    }
    let purpose = SitePackPurpose::Promote {
        org_set: &set_label,
    };
    let approvals = match approvals_for(database, tenant, captured, purpose, requested_by).await? {
        Ok(approvals) => approvals,
        Err(refusal) => {
            for pack in captured.packs() {
                audit_change(
                    "promotion_refused",
                    captured,
                    Some(pack),
                    requested_by,
                    refusal.to_string(),
                    refusal.requests.first().cloned(),
                );
            }
            return Ok(SitePackChange::Refused(refusal));
        }
    };
    let promotion = org_set
        .promote(captured, &approvals, requested_by, publisher)
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    for approval in &approvals {
        let pack = captured.packs().iter().find(|pack| pack.pack.name == approval.pack);
        audit_change(
            "promoted",
            captured,
            pack,
            requested_by,
            format!(
                "{} {} the organization's set {set_label}, approved by {}",
                promotion.version_identity,
                if promotion.already_present {
                    "was already in"
                } else {
                    "added to"
                },
                approval.decided_by
            ),
            Some(approval.request_id.clone()),
        );
    }
    tracing::info!(
        target: "ah_audit",
        event = "site_pack_promoted",
        extension = %promotion.version_identity,
        org_set = %set_label,
        requested_by,
        "a site pack version entered the organization's set"
    );
    Ok(SitePackChange::Done(promotion))
}

/// Publish the captured Extension's site packs outward through `target`
/// (SITE-AREQ2): only when
///
/// 1. each pack's exact version was reviewed: a person holding `org.change`
///    approved its promotion to `org_set` (refused with
///    [`SITE_PACK_UNREVIEWED`] otherwise, raising nothing: promote it
///    first); and
/// 2. a person holding `publication.approve` approved each pack's exact
///    version for this target. Without that it raises the requests and sends
///    nothing.
///
/// The target receives the captured bytes those hashes cover and nothing
/// else.
pub async fn publish_site_packs(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    captured: &CapturedSitePacks,
    org_set: &OrgSitePackSet,
    target: &dyn SitePackPublisher,
    requested_by: &str,
) -> ServerResult<SitePackChange<SitePackPublication>> {
    let set_label = org_set.label();
    let target_label = target.target();
    let mut unreviewed = Vec::new();
    for pack in captured.packs() {
        let subject = site_pack_subject(captured, pack);
        let reviewed = find_site_pack_approval(
            database,
            tenant,
            &subject,
            SitePackPurpose::Promote {
                org_set: &set_label,
            },
        )
        .await?;
        if !matches!(reviewed, Some(SitePackApproval::Approved { .. })) {
            unreviewed.push(format!("{} (version {})", subject.pack, subject.pack_hash));
        }
    }
    // The set must hold these bytes too: the approval of a promotion that
    // never ran, or of a version later replaced by hand, reviews nothing.
    let in_set = matches!(
        org_set.presence(captured),
        Ok(OrgSetPresence::Present { .. })
    );
    if !unreviewed.is_empty() || !in_set {
        let message = format!(
            "publishing outward needs each pack's exact version reviewed first: promoted to the \
             organization's set {set_label} with a person's approval under org.change \
             (`ah extensions site-pack promote`); not reviewed: {}",
            if unreviewed.is_empty() {
                format!("{} is not in the set", captured.identity())
            } else {
                unreviewed.join(", ")
            }
        );
        audit_change(
            "publication_refused",
            captured,
            None,
            requested_by,
            format!("{SITE_PACK_UNREVIEWED}: {message}"),
            None,
        );
        return Ok(SitePackChange::Refused(SitePackChangeRefusal {
            code: SITE_PACK_UNREVIEWED,
            message,
            requests: Vec::new(),
        }));
    }
    let purpose = SitePackPurpose::Publish {
        target: &target_label,
    };
    let approvals = match approvals_for(database, tenant, captured, purpose, requested_by).await? {
        Ok(approvals) => approvals,
        Err(refusal) => {
            for pack in captured.packs() {
                audit_change(
                    "publication_refused",
                    captured,
                    Some(pack),
                    requested_by,
                    refusal.to_string(),
                    refusal.requests.first().cloned(),
                );
            }
            return Ok(SitePackChange::Refused(refusal));
        }
    };
    let publication = target
        .publish(captured)
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    for approval in &approvals {
        let pack = captured.packs().iter().find(|pack| pack.pack.name == approval.pack);
        audit_change(
            "published",
            captured,
            pack,
            requested_by,
            format!(
                "{} published to {target_label}, approved by {}",
                publication.version_identity, approval.decided_by
            ),
            Some(approval.request_id.clone()),
        );
    }
    Ok(SitePackChange::Done(publication))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject(hash: &str) -> SitePackSubject {
        SitePackSubject {
            pack: "shop-ext/shop".into(),
            pack_hash: hash.into(),
            extension_identity: "shop-ext@1.0.0+blake3:00".into(),
            source: "unsigned".into(),
            domains: vec!["shop.example".into()],
            scripts: vec![("search".into(), "scripts/search.js".into())],
            default_mode: "read-only".into(),
            terms_posture: "allows-reading".into(),
            login: "none".into(),
            location: "/tmp/shop-ext".into(),
        }
    }

    #[test]
    fn a_request_matches_only_its_own_pack_and_hash() {
        let document = ApprovalDocument {
            category: "org.change".into(),
            step: subject_step(&subject("aa"), SitePackPurpose::Run),
            evidence: Vec::new(),
            requested_by: None,
            surface: None,
            decision: None,
            covered_by: None,
            pending_grant: None,
            pending_policy: None,
            also_requires: Vec::new(),
            also_covered_by: Vec::new(),
            order: None,
            audit: Vec::new(),
        };
        let run = SitePackPurpose::Run;
        assert!(is_request_for(&document, &subject("aa"), run));
        assert!(!is_request_for(&document, &subject("bb"), run));
        let mut other = subject("aa");
        other.pack = "shop-ext/other".into();
        assert!(!is_request_for(&document, &other, run));
        let mut wrong_category = document.clone();
        // `publication.approve` publishes a pack outward (SP2); it is not the
        // run gate's category.
        wrong_category.category = "publication.approve".into();
        assert!(!is_request_for(&wrong_category, &subject("aa"), run));
        // A run's approval is neither a promotion nor a publication.
        let promote = SitePackPurpose::Promote { org_set: "/org" };
        assert!(!is_request_for(&document, &subject("aa"), promote));
    }

    #[test]
    fn a_promotion_or_publication_is_bound_to_its_extension_version_and_place() {
        let blank = |purpose: SitePackPurpose<'_>| ApprovalDocument {
            category: purpose.category().into(),
            step: subject_step(&subject("aa"), purpose),
            evidence: Vec::new(),
            requested_by: None,
            surface: None,
            decision: None,
            covered_by: None,
            pending_grant: None,
            pending_policy: None,
            also_requires: Vec::new(),
            also_covered_by: Vec::new(),
            order: None,
            audit: Vec::new(),
        };
        let promote = SitePackPurpose::Promote { org_set: "/org" };
        let document = blank(promote);
        assert_eq!(document.category, "org.change");
        assert!(is_request_for(&document, &subject("aa"), promote));
        assert!(!is_request_for(
            &document,
            &subject("aa"),
            SitePackPurpose::Promote { org_set: "/other" }
        ));
        let mut rebuilt = subject("aa");
        rebuilt.extension_identity = "shop-ext@1.0.0+blake3:11".into();
        assert!(!is_request_for(&document, &rebuilt, promote));

        let publish = SitePackPurpose::Publish {
            target: "registry:/m",
        };
        let document = blank(publish);
        assert_eq!(document.category, "publication.approve");
        assert!(is_request_for(&document, &subject("aa"), publish));
        assert!(!is_request_for(
            &document,
            &subject("aa"),
            SitePackPurpose::Publish {
                target: "registry:/n"
            }
        ));
        assert!(!is_request_for(&document, &subject("aa"), promote));
    }
}
