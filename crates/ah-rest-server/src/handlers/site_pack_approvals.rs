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
//! `org.change` ([`SITE_PACK_APPROVAL_CATEGORY`]: admitting code into what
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

use ah_local_db::{
    CreateApprovalRequestParams, LoginRequestFilter, LoginRequestRecord, LoginRequestStore,
    LoginStatus as DbStatus, RequestKind, TenantContext,
};
use ah_rest_api_contract::{
    ApprovalActorKind, ApprovalAuditEntry, ApprovalAuditEvent, ApprovalDetail, ApprovalDocument,
    ApprovalEvidence, ApprovalOutcome, ApprovalStep, ApprovalStepKind, SITE_PACK_APPROVAL_CATEGORY,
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

/// Whether `document` is a site-pack request for exactly `subject`.
fn is_request_for(document: &ApprovalDocument, subject: &SitePackSubject) -> bool {
    let value = |label: &str| {
        document
            .step
            .details
            .iter()
            .find(|detail| detail.label == label)
            .map(|detail| detail.value.as_str())
    };
    document.step.kind == ApprovalStepKind::SitePack
        && document.category == SITE_PACK_APPROVAL_CATEGORY.as_str()
        && value(DETAIL_PACK) == Some(subject.pack.as_str())
        && value(DETAIL_PACK_HASH) == Some(subject.pack_hash.as_str())
}

/// The step a request for `subject` carries.
fn subject_step(subject: &SitePackSubject) -> ApprovalStep {
    let mut details = vec![
        detail(DETAIL_PACK, &subject.pack),
        detail(DETAIL_PACK_HASH, &subject.pack_hash),
        detail(DETAIL_EXTENSION, &subject.extension_identity),
        detail(DETAIL_SOURCE, &subject.source),
        detail(DETAIL_DEFAULT_MODE, &subject.default_mode),
        detail(DETAIL_TERMS_POSTURE, &subject.terms_posture),
        detail(DETAIL_LOGIN, &subject.login),
    ];
    details.extend(subject.domains.iter().map(|domain| detail(DETAIL_DOMAIN, domain)));
    details.extend(
        subject
            .scripts
            .iter()
            .map(|(name, path)| detail(DETAIL_SCRIPT, format!("{name}: {path}"))),
    );
    ApprovalStep {
        kind: ApprovalStepKind::SitePack,
        summary: format!(
            "let site pack {} run in a credentialed browser profile (version {})",
            subject.pack, subject.extension_identity
        ),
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

/// Whether a person approved `subject`; raise a request for a person when
/// none is approved, pending or rejected (module docs). `requested_by` names
/// who asked (an agent session, or the person at the terminal), for the card
/// and the audit trail.
pub async fn site_pack_approval(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    subject: &SitePackSubject,
    requested_by: &str,
) -> ServerResult<SitePackApproval> {
    let store = LoginRequestStore::new(database, tenant);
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
        if !is_request_for(&document, subject) {
            continue;
        }
        let request_id = row.id.0.to_string();
        match (row.status, document.decision.as_ref()) {
            (DbStatus::Completed, Some(decision))
                if decision.outcome == ApprovalOutcome::Approved =>
            {
                return Ok(SitePackApproval::Approved {
                    request_id,
                    decided_by: decision.decided_by.clone(),
                });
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
        return Ok(SitePackApproval::Pending { request_id });
    }
    if let Some(rejected) = rejected {
        return Ok(rejected);
    }
    let record = raise(&store, subject, requested_by).await?;
    Ok(SitePackApproval::Raised {
        request_id: record.id.0.to_string(),
    })
}

async fn raise(
    store: &LoginRequestStore<'_>,
    subject: &SitePackSubject,
    requested_by: &str,
) -> ServerResult<LoginRequestRecord> {
    let document = ApprovalDocument {
        category: SITE_PACK_APPROVAL_CATEGORY.as_str().to_string(),
        step: subject_step(subject),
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
                "a run of site pack {} needs a person's approval of version {}",
                subject.pack, subject.pack_hash
            )),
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
        pack = %subject.pack,
        pack_hash = %subject.pack_hash,
        request = %record.id.0,
        requested_by,
        "a site pack version waits for a person's approval"
    );
    Ok(record)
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
            step: subject_step(&subject("aa")),
            evidence: Vec::new(),
            requested_by: None,
            surface: None,
            decision: None,
            covered_by: None,
            pending_grant: None,
            also_requires: Vec::new(),
            also_covered_by: Vec::new(),
            order: None,
            audit: Vec::new(),
        };
        assert!(is_request_for(&document, &subject("aa")));
        assert!(!is_request_for(&document, &subject("bb")));
        let mut other = subject("aa");
        other.pack = "shop-ext/other".into();
        assert!(!is_request_for(&document, &other));
        let mut wrong_category = document.clone();
        // `publication.approve` publishes a pack outward (SP2); it is not the
        // run gate's category.
        wrong_category.category = "publication.approve".into();
        assert!(!is_request_for(&wrong_category, &subject("aa")));
    }
}
