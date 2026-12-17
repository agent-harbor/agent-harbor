// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Approval requests and session capabilities
//! (`specs/Interactive-Login-Requests.md` § Approval requests, APR-AREQ1,
//! APR-AREQ2 and APR-AREQ4).
//!
//! An approval request is a kind of the durable request the login request
//! defines: the same lifecycle ([`LoginStatus`]: `Pending → Completed |
//! Expired | Withdrawn`), the same resume through `Session::deliver` and the
//! same store. `Completed` means a person answered it; the answer is the
//! [`ApprovalDecisionRecord`] (approved, approved after an edit, or rejected
//! with a reason). A session capability grant (APR-AREQ4) is the same record
//! kind with a longer life: `Pending` is in force, `Withdrawn` is revoked,
//! `Expired` is past its expiry; a workspace or organization capability
//! policy is a pending record that is edited in place.
//!
//! The documents here are what the store keeps in a row's `approval` column
//! and what the REST resources serve. Wire spellings are camelCase; a request
//! category is spelled as in `Organizational-Context.md`
//! (`publication.approve`, `spend.approve`, `legal.approve`).

use serde::{Deserialize, Serialize};

use crate::LoginStatus;
use crate::org::RequestCategory;

/// The categories an approval request can name: the ones
/// `specs/Interactive-Login-Requests.md` APR-AREQ2 assigns to steps
/// (`publication.approve` for a message to a new counterparty,
/// `spend.approve` for an offer or a payment, `legal.approve` for a
/// contract).
pub const APPROVAL_CATEGORIES: [RequestCategory; 3] = [
    RequestCategory::PublicationApprove,
    RequestCategory::SpendApprove,
    RequestCategory::LegalApprove,
];

/// The category of a [`ApprovalStepKind::SitePack`] request: `org.change`.
///
/// Approving a pack version admits code into what runs under the
/// organization's logins, the same authority that changes the organization's
/// own set of packs in `.ah/org/` (`specs/Extensions.md` § "Site packs",
/// SITE-AREQ1 and SITE-AREQ3). It is deliberately not `publication.approve`,
/// which SITE-AREQ2 reserves for publishing a pack outward (milestone SP2), so
/// the grant that publishes a pack does not also let its code run, nor the
/// reverse. Only a request Agent Harbor's own trust gate raises has this
/// category: `POST /api/v1/approval-requests` still accepts only
/// [`APPROVAL_CATEGORIES`] and refuses a `site_pack` step.
pub const SITE_PACK_APPROVAL_CATEGORY: RequestCategory = RequestCategory::OrgChange;

/// The category of an [`ApprovalStepKind::SetupPlan`] request: changing what
/// an installed Extension configures in the organization is the authority that
/// changes the organization's configuration.
pub const SETUP_PLAN_CATEGORY: RequestCategory = RequestCategory::OrgChange;

/// The category of a [`ApprovalStepKind::SitePackPromotion`] request:
/// `org.change`, the authority over the organization's own set in
/// `.ah/org/` (`specs/Extensions.md` § "Promotion and publication",
/// SITE-AREQ2).
pub const SITE_PACK_PROMOTION_CATEGORY: RequestCategory = RequestCategory::OrgChange;

/// The category of a [`ApprovalStepKind::SitePackPublication`] request:
/// `publication.approve`, which SITE-AREQ2 reserves for publishing a pack
/// outward. Only that grant decides it; `org.change` alone does not.
pub const SITE_PACK_PUBLICATION_CATEGORY: RequestCategory = RequestCategory::PublicationApprove;

/// What the step does outside Agent Harbor (APR-AREQ1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStepKind {
    /// A message to a counterparty; the only editable kind.
    Message,
    /// Accepting an offer or committing to a seller.
    Offer,
    /// Accepting a hosting provider's server-transfer token.
    Transfer,
    /// A payment the agent prepared.
    Payment,
    /// A contract to sign.
    Contract,
    /// Solving a site's captcha through a solver service.
    Captcha,
    /// Running an exact version of a site pack that is not signed in a
    /// credentialed browser profile (`specs/Extensions.md` § "Site packs",
    /// SITE-AREQ3). The step's `details` carry the pack (`pack`), the
    /// Extension version (`extension`), the pack's content hash (`packHash`),
    /// its domains and scripts; an approval covers that hash only. Its
    /// category is [`SITE_PACK_APPROVAL_CATEGORY`] (`org.change`), and only
    /// Agent Harbor's trust gate raises one: an agent cannot through
    /// `POST /api/v1/approval-requests`. No session capability covers it, so
    /// a person always decides.
    SitePack,
    /// Adding an exact version of a site pack (and the Extension version
    /// that carries it) to the organization's set in `.ah/org/extensions`
    /// (`specs/Extensions.md` § "Promotion and publication", SITE-AREQ2).
    /// The `details` carry the pack, its content hash (`packHash`), the
    /// Extension version identity (`extension`) and the set (`orgSet`); an
    /// approval covers that hash and that Extension version only. Its
    /// category is [`SITE_PACK_PROMOTION_CATEGORY`] (`org.change`); only
    /// Agent Harbor's promotion gate raises one, and no session capability
    /// covers it.
    SitePackPromotion,
    /// Publishing an exact version of a site pack outward, to a Marketplace
    /// target (`specs/Extensions.md` § "Promotion and publication",
    /// SITE-AREQ2). The `details` carry the pack, `packHash`, `extension`
    /// and the target (`target`); an approval covers that hash, that
    /// Extension version and that target only. Its category is
    /// [`SITE_PACK_PUBLICATION_CATEGORY`] (`publication.approve`); only Agent
    /// Harbor's publication gate raises one, and no session capability covers
    /// it.
    SitePackPublication,
    /// An Extension's setup plan (`specs/Extensions.md` § "The setup plan and
    /// its operations"): the typed operations a setup session will apply. The
    /// `details` carry the Extension (`extension`), the plan's hash
    /// (`planHash`) and one `operation` per typed operation; an approval
    /// covers that hash only. Its category is [`SETUP_PLAN_CATEGORY`]
    /// (`org.change`); only the hub raises one, when a setup session submits
    /// its plan, and no session capability covers it, so a person decides.
    SetupPlan,
}

impl ApprovalStepKind {
    /// The kinds only Agent Harbor's own site-pack gates raise, each decided
    /// under exactly one category: `POST /api/v1/approval-requests` refuses
    /// them, so no caller words a card for a pack hash it chose.
    pub fn gate_raised_category(self) -> Option<RequestCategory> {
        match self {
            ApprovalStepKind::SitePack => Some(SITE_PACK_APPROVAL_CATEGORY),
            ApprovalStepKind::SitePackPromotion => Some(SITE_PACK_PROMOTION_CATEGORY),
            ApprovalStepKind::SitePackPublication => Some(SITE_PACK_PUBLICATION_CATEGORY),
            ApprovalStepKind::SetupPlan => Some(SETUP_PLAN_CATEGORY),
            ApprovalStepKind::Message
            | ApprovalStepKind::Offer
            | ApprovalStepKind::Transfer
            | ApprovalStepKind::Payment
            | ApprovalStepKind::Contract
            | ApprovalStepKind::Captcha => None,
        }
    }
}

/// One labelled fact the person needs to judge the step: a term of an offer,
/// the price of a transfer, the amount or reference of a payment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ApprovalDetail {
    /// What the value is (`price`, `reference`, `term`, …).
    pub label: String,
    /// The value, exactly as it will be used.
    pub value: String,
}

/// The step's exact content: what will happen if it is approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalStep {
    /// What kind of step it is.
    pub kind: ApprovalStepKind,
    /// One line saying what will happen.
    pub summary: String,
    /// Who it is addressed to or concerns: the message's recipient, the
    /// seller, the payee.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterparty: Option<String>,
    /// The approved template (a key of the workspace policy's `templates`) the
    /// message is, or claims to be, an instance of. The name alone covers
    /// nothing: a grant limited to templates covers only a step Agent Harbor
    /// rendered itself from this template (`renderedFromTemplate`,
    /// [`CapabilityLimits::templates`]); text the agent wrote, whatever it
    /// names here, waits for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The field values the agent supplies to render `template`. When
    /// present, Agent Harbor renders the step's text from the approved
    /// template and these values and the agent supplies no `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_fields: Option<std::collections::BTreeMap<String, String>>,
    /// Set by Agent Harbor, never by the caller (a request's value is
    /// ignored): the text was rendered by Agent Harbor from the approved
    /// `template` and `templateFields`.
    #[serde(default)]
    pub rendered_from_template: bool,
    /// The exact text of a message. A step with text can be edited before it
    /// is approved; a step without cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The terms the person judges: offer terms, price, payee, amount,
    /// reference.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<ApprovalDetail>,
    /// The site the step acts on (the captcha's site, the provider's console);
    /// a grant limited to sites covers a step by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// The amount the step commits, in minor units of `currency` (cents), for
    /// the steps that spend: an offer, a transfer, a payment. A grant with a
    /// cap never covers a spending step that states none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_minor: Option<u64>,
    /// The currency of `amount_minor` (ISO 4217).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

/// The longest value an agent may supply for one template field.
pub const MAX_TEMPLATE_FIELD_CHARS: usize = 500;

/// An approved message template: text with `{{field}}` placeholders (field
/// names are lowercase letters, digits and `_`). Agent Harbor renders a
/// message from it and the values an agent supplies, so the wording is the
/// person's and only the values are the agent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct MessageTemplate {
    /// The text, with `{{field}}` placeholders.
    pub body: String,
    /// The subject of an email rendered from this template, with
    /// `{{field}}` placeholders that must be fields of the body. An email's
    /// subject is words the counterparty reads too, so a template-covered
    /// email takes its subject from here and never from the agent; a template
    /// without one cannot be used to send an email.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

/// The longest subject an email may carry (characters), rendered or not.
pub const MAX_EMAIL_SUBJECT_CHARS: usize = 200;

/// One piece of a template body.
enum TemplatePart<'a> {
    Literal(&'a str),
    Field(&'a str),
}

impl MessageTemplate {
    /// Split the body into literals and placeholders; a malformed placeholder
    /// (unclosed, empty, or with a character outside `[a-z0-9_]`) is an error.
    fn parts(&self) -> Result<Vec<TemplatePart<'_>>, String> {
        Self::parse(&self.body)
    }

    /// [`Self::parts`] of any template text.
    fn parse(text: &str) -> Result<Vec<TemplatePart<'_>>, String> {
        let mut parts = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find("{{") {
            if open > 0 {
                parts.push(TemplatePart::Literal(&rest[..open]));
            }
            let after = &rest[open + 2..];
            let close = after
                .find("}}")
                .ok_or_else(|| "a template placeholder is not closed".to_string())?;
            let name = &after[..close];
            if name.is_empty()
                || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(format!("'{name}' is not a valid template field name"));
            }
            parts.push(TemplatePart::Field(name));
            rest = &after[close + 2..];
        }
        if !rest.is_empty() {
            parts.push(TemplatePart::Literal(rest));
        }
        Ok(parts)
    }

    /// The field names the body uses, in order of first use.
    pub fn fields(&self) -> Result<Vec<String>, String> {
        let mut names: Vec<String> = Vec::new();
        for part in self.parts()? {
            if let TemplatePart::Field(name) = part {
                if !names.iter().any(|known| known == name) {
                    names.push(name.to_string());
                }
            }
        }
        Ok(names)
    }

    /// Render the body with `values`: every field must have a value, no value
    /// may be left over, and a value is bounded and substituted literally (a
    /// `{{...}}` inside a value is not expanded again).
    pub fn render(
        &self,
        values: &std::collections::BTreeMap<String, String>,
    ) -> Result<String, String> {
        let names = self.fields()?;
        if let Some(missing) = names.iter().find(|name| !values.contains_key(*name)) {
            return Err(format!("the template needs a value for '{missing}'"));
        }
        if let Some(extra) = values.keys().find(|key| !names.contains(key)) {
            return Err(format!("the template has no field '{extra}'"));
        }
        if let Some((name, _)) = values
            .iter()
            .find(|(_, value)| value.chars().count() > MAX_TEMPLATE_FIELD_CHARS)
        {
            return Err(format!(
                "the value of '{name}' is longer than {MAX_TEMPLATE_FIELD_CHARS} characters"
            ));
        }
        let mut out = String::new();
        for part in self.parts()? {
            match part {
                TemplatePart::Literal(text) => out.push_str(text),
                TemplatePart::Field(name) => out.push_str(&values[name]),
            }
        }
        Ok(out)
    }

    /// Check the subject: well-formed, using only fields the body uses, and
    /// as a literal (before any value is substituted) free of control
    /// characters and within [`MAX_EMAIL_SUBJECT_CHARS`]. A template without
    /// a subject is valid (it just cannot be sent as an email).
    pub fn check_subject(&self) -> Result<(), String> {
        let Some(subject) = &self.subject else {
            return Ok(());
        };
        let body_fields = self.fields()?;
        for part in Self::parse(subject)? {
            match part {
                TemplatePart::Field(name) if !body_fields.iter().any(|f| f == name) => {
                    return Err(format!(
                        "the subject uses '{name}', which the body does not"
                    ));
                }
                TemplatePart::Literal(text) if text.chars().any(char::is_control) => {
                    return Err("the subject carries a control character".to_string());
                }
                _ => {}
            }
        }
        if subject.trim().is_empty() {
            return Err("the subject is empty".to_string());
        }
        Ok(())
    }

    /// Render the subject with `values` (the values [`Self::render`] takes):
    /// substituted literally, and refused when the result carries a control
    /// character (a value could otherwise inject a header line) or is longer
    /// than [`MAX_EMAIL_SUBJECT_CHARS`]. `Err` also when the template has no
    /// subject.
    pub fn render_subject(
        &self,
        values: &std::collections::BTreeMap<String, String>,
    ) -> Result<String, String> {
        self.check_subject()?;
        let subject = self.subject.as_deref().ok_or_else(|| {
            "the template defines no subject, so it cannot be sent as an email".to_string()
        })?;
        let mut out = String::new();
        for part in Self::parse(subject)? {
            match part {
                TemplatePart::Literal(text) => out.push_str(text),
                TemplatePart::Field(name) => out.push_str(
                    values
                        .get(name)
                        .ok_or_else(|| format!("the template needs a value for '{name}'"))?,
                ),
            }
        }
        if out.chars().any(char::is_control) {
            return Err("a field value puts a control character in the subject".to_string());
        }
        if out.chars().count() > MAX_EMAIL_SUBJECT_CHARS {
            return Err(format!(
                "the subject is longer than {MAX_EMAIL_SUBJECT_CHARS} characters"
            ));
        }
        Ok(out)
    }
}

/// One piece of what the agent gathered: a captured page, the thread so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ApprovalEvidence {
    /// What it is (`capture`, `thread`, …).
    pub kind: String,
    /// A short title.
    pub label: String,
    /// Where to open it (a URL or a path to the capture); never the
    /// contents of a payment, identity or address field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// A short excerpt, when the person should not have to open it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

/// Who acted. An agent's credential is never accepted as an approver; it is
/// recorded so a refusal can be audited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalActorKind {
    /// A person.
    Person,
    /// An agent (a session's credential).
    Agent,
    /// Agent Harbor itself (the expiry sweep, a capability grant's use).
    System,
}

/// What an audit entry records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAuditEvent {
    /// An agent raised the request.
    Raised,
    /// A person approved it as it was.
    Approved,
    /// A person edited the text and approved it.
    EditedAndApproved,
    /// A person rejected it.
    Rejected,
    /// An attempt to decide, grant or change something was refused; the
    /// record stayed as it was.
    Refused,
    /// It passed its expiry.
    Expired,
    /// It was withdrawn.
    Withdrawn,
    /// A capability grant (or a policy) was made.
    Granted,
    /// A capability grant covered a step: it was spent from the grant.
    Used,
    /// A capability grant was revoked.
    Revoked,
    /// A granted step was announced in the inbox and began its cancel window.
    Announced,
    /// A person cancelled a granted step in its cancel window.
    Cancelled,
    /// A capability policy was changed.
    PolicyChanged,
    /// The workspace's capability policy settled the step (APR-AREQ9).
    PolicySettled,
    /// An `unattended` entry did not cover the step, which was outside its
    /// limits: the step went to a person (policy outcome `limit_exceeded`).
    LimitExceeded,
    /// When its cancel window ended the step's capability was no longer
    /// `unattended`: it went back to a person (APR-AREQ10).
    ReturnedToPerson,
}

/// One append-only entry of a request's audit trail (APR-AREQ1: every
/// decision is audited; APR-AREQ4: every use of a capability grant is).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalAuditEntry {
    /// When (ISO 8601, UTC, milliseconds).
    pub at: String,
    /// What happened.
    pub event: ApprovalAuditEvent,
    /// Who did it; absent for the system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// What kind of actor it was.
    pub actor_kind: ApprovalActorKind,
    /// The grant that authorized the actor (`publication.approve`), when one
    /// did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    /// Why, in a sentence: a rejection's reason, a refusal's cause, the
    /// grant a use went through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// For `policy_changed`: what changed (APR-AREQ10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_change: Option<Box<PolicyChangeRecord>>,
}

/// What a `policy_changed` audit entry records (APR-AREQ10).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PolicyChangeRecord {
    /// The person credential presented (`ui-token`, `ui-token+os-confirmation`,
    /// `passkey`, `jwt`).
    pub credential: String,
    /// The revision before the change.
    pub revision_before: u64,
    /// The revision after it.
    pub revision_after: u64,
    /// The preset before, when the change set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_before: Option<crate::capability_policy::Preset>,
    /// The preset after, when the change set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_after: Option<crate::capability_policy::Preset>,
    /// Every entry changed, with its old and new values.
    #[serde(default)]
    pub entries: Vec<PolicyEntryChange>,
    /// The other fields the change replaced (`ceiling`, `defaults`, …).
    #[serde(default)]
    pub fields: Vec<String>,
    /// Every capability whose effective effect changed, per context.
    #[serde(default)]
    pub effective: Vec<crate::capability_policy::EffectChange>,
}

/// One entry of a policy (an effect entry, or a cap entry) a change touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PolicyEntryChange {
    /// Its key.
    pub key: String,
    /// Its value before; absent when it was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<serde_json::Value>,
    /// Its value after; absent when it was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<serde_json::Value>,
}

/// How a request was answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    /// The person said yes (with the original text or an edited one).
    Approved,
    /// The person said no.
    Rejected,
}

/// The answer to a request. Present once the request is `Completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalDecisionRecord {
    /// Approved or rejected.
    pub outcome: ApprovalOutcome,
    /// Who decided.
    pub decided_by: String,
    /// When (ISO 8601).
    pub decided_at: String,
    /// The text the agent sends: the person's edit, or the original text
    /// when approved unchanged. Absent for a step without text and for a
    /// rejection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_text: Option<String>,
    /// Whether the person changed the text.
    #[serde(default)]
    pub edited: bool,
    /// A rejection's reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Who settled it (APR-AREQ9): a person, a grant or the policy. Absent on
    /// a record written before the policy layer; [`Self::settled_by`] reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<DecisionKind>,
    /// For a policy settlement, `policy:<policy id>@<revision>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// For a policy settlement, the entry that decided. Boxed: a decision is
    /// held across awaits inside every request document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<Box<PolicySettlement>>,
}

impl ApprovalDecisionRecord {
    /// Who settled it: the recorded kind, or for an older record its
    /// `decidedBy` (`capability-grant:<id>` was a grant).
    pub fn settled_by(&self) -> DecisionKind {
        self.kind.unwrap_or_else(|| {
            if self.decided_by.starts_with("capability-grant:") {
                DecisionKind::Grant
            } else {
                DecisionKind::Person
            }
        })
    }

    /// Who settled it, as the CLI and the cards say it: `person`,
    /// `grant:<id>` or `policy:<id>@<revision>`.
    pub fn settled_by_label(&self) -> String {
        match self.settled_by() {
            DecisionKind::Person => "person".to_string(),
            DecisionKind::Grant => format!(
                "grant:{}",
                self.decided_by.strip_prefix("capability-grant:").unwrap_or(&self.decided_by)
            ),
            DecisionKind::Policy => self.subject.clone().unwrap_or_else(|| self.decided_by.clone()),
        }
    }
}

/// Who settled a request (APR-AREQ9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// A person decided it.
    Person,
    /// A session grant covered it.
    Grant,
    /// The workspace policy settled it.
    Policy,
}

/// The entry of the workspace policy that settled a step (APR-AREQ9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PolicySettlement {
    /// `workspace`.
    pub scope: PolicyScope,
    /// The workspace whose policy it was; absent for the tenant default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The policy's revision.
    pub revision: u64,
    /// The entry's key.
    pub key: String,
    /// The context.
    pub context: crate::capability_policy::PolicyContext,
    /// The effect (`unattended`).
    pub effect: crate::capability_policy::Effect,
}

/// How the person's step on an approval request's surface is known to be done
/// (APR-AREQ3: "the person's confirmation or a confirmation Agent Harbor can
/// verify").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalCompletion {
    /// The person says it is done: approving the request on the card is the
    /// confirmation. The default.
    #[default]
    PersonConfirms,
    /// Agent Harbor verifies it: the surface's page has reached a page at or
    /// under `url` (same origin, path at a segment boundary), a page only the
    /// completed step leads to, such as an order confirmation. Agent Harbor
    /// reads the page's address itself, and refuses an agent's action that
    /// would open such a page.
    #[serde(rename_all = "camelCase")]
    PageUrlStartsWith {
        /// The prefix of the confirmation page.
        url: String,
    },
}

/// The live page an approval request carries, prepared up to the person's step
/// (APR-AREQ3). It is not recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalSurface {
    /// The page the surface opens on (http or https).
    pub url: String,
    /// How completion is known.
    #[serde(default)]
    pub completion: ApprovalCompletion,
    /// The id of the vault payment method (APR-AREQ5) Agent Harbor fills the
    /// payment fields from when the session holds the payment capability that
    /// covers this request. The id only: the details never leave the vault
    /// except into the page's own fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_method: Option<String>,
}

/// One action an agent asks Agent Harbor to take on a request's surface
/// (`POST /api/v1/approval-requests/{id}/surface/actions`). There is no raw
/// keyboard input and no script: typing is `type`, and it is refused for
/// payment, identity and address fields (APR-AREQ3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SurfaceAction {
    /// Open a page.
    Navigate {
        /// An http or https URL.
        url: String,
    },
    /// Click an element.
    Click {
        /// A CSS selector naming exactly one element.
        selector: String,
    },
    /// Put text into a field that is not a payment, identity or address field.
    Type {
        /// A CSS selector naming exactly one field.
        selector: String,
        /// The text.
        text: String,
    },
    /// List the page's form fields and how each is classified. Never values.
    Fields,
    /// Fill the page's payment fields from the request's vault payment method.
    /// Allowed only when a payment grant of the session covered the request
    /// (within its caps and payees) and the page is on the request's site.
    FillPayment,
}

/// A form field of a surface's page, as an agent may see it: what the page says
/// it is and how Agent Harbor classifies it. Never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SurfaceField {
    /// A selector that names exactly this field.
    pub selector: String,
    /// `input`, `textarea`, `select` or `contenteditable`.
    pub tag: String,
    /// The input type.
    pub input_type: String,
    /// The `name` attribute.
    pub name: String,
    /// The label text.
    pub label: String,
    /// `payment`, `identity`, `address` or `other`.
    pub class: String,
    /// Whether an agent may type into it (false for every class but `other`).
    pub agent_may_type: bool,
}

/// What a surface action did. Never carries a field's value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SurfaceActionResult {
    /// The page's address after the action.
    pub url: String,
    /// For `fields`: the page's form fields and their classification.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<SurfaceField>,
    /// For `fill_payment`: the payment fields Agent Harbor filled, by role.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filled: Vec<String>,
    /// For `fill_payment`: the sensitive fields left for the person, by class.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_for_person: Vec<String>,
}

/// The document an approval request keeps in its row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalDocument {
    /// The category whose grant a person needs to decide it
    /// (`publication.approve`, `spend.approve`, `legal.approve`).
    pub category: String,
    /// What will happen.
    pub step: ApprovalStep,
    /// What the agent gathered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<ApprovalEvidence>,
    /// The agent (or other principal) that raised it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
    /// The live surface prepared up to the person's step, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<ApprovalSurface>,
    /// How it was answered, once it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ApprovalDecisionRecord>,
    /// The capability grant that covered the step, when no person had to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered_by: Option<String>,
    /// A granted step waiting out its cancel window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_grant: Option<PendingGrant>,
    // Boxed, as `order` is: the document is held across awaits by many
    // request futures, and an inline settlement grows each of them.
    /// A step the workspace policy settled, waiting out its cancel window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_policy: Option<Box<PendingPolicy>>,
    /// Categories a decider must hold besides `category` (a lease needs
    /// `legal.approve` besides `spend.approve`). One person holding all of
    /// them decides; a session covers the request alone only when it holds a
    /// grant for each required category (`pay` and `sign` for a lease), each
    /// within its limits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_requires: Vec<String>,
    /// The grants that covered the categories of `also_requires`, once the
    /// step completed on grants (`covered_by` is the grant of `category`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_covered_by: Vec<String>,
    // Boxed: most requests carry no order, and the document is held across
    // awaits by many request futures, whose size an inline order would grow
    // by hundreds of bytes each (it overflowed a test thread's stack).
    /// The prepared compute order this request carries (FBAL-AREQ9), and
    /// whether its machines have enrolled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Box<crate::compute_orders::PreparedOrder>>,
    /// The append-only audit trail.
    #[serde(default)]
    pub audit: Vec<ApprovalAuditEntry>,
}

/// Links of an approval request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ApprovalRequestLinks {
    /// The request.
    #[serde(rename = "self")]
    pub self_link: String,
    /// Where a person decides it.
    pub decision: String,
    /// Where it is withdrawn.
    pub withdraw: String,
}

/// An approval request as the REST API serves it.
///
/// `GET /api/v1/approval-requests/{id}` is also what a requester without a
/// session long-polls: `Pending` until a person answers, then `Completed`
/// with the [`ApprovalDecisionRecord`], or `Expired` or `Withdrawn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    /// The request id.
    pub id: String,
    /// Where it is in its lifecycle.
    pub status: LoginStatus,
    /// The category a decider must hold.
    pub category: String,
    /// What will happen.
    pub step: ApprovalStep,
    /// What the agent gathered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<ApprovalEvidence>,
    /// The task that raised it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The session that raised it, and that waits on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The agent that raised it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
    /// The live surface prepared up to the person's step, when there is one
    /// (`GET /api/v1/approval-requests/{id}/surface` hands a viewer its
    /// handle). It is never recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<ApprovalSurface>,
    /// When it was raised.
    pub created_at: String,
    /// When it left `Pending`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    /// When it expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// How it was answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ApprovalDecisionRecord>,
    /// The capability grant that covered it, when no person had to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered_by: Option<String>,
    /// The grants that covered the further categories it required (the
    /// signing grant of a lease), when no person had to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_covered_by: Vec<String>,
    /// A granted step waiting out its cancel window; a person can cancel it
    /// (`withdraw`) until `runsAt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_grant: Option<PendingGrant>,
    /// A step the workspace policy settled, waiting out its cancel window; a
    /// person can cancel it until `runsAt` (APR-AREQ9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_policy: Option<Box<PendingPolicy>>,
    /// Who settled it, once someone did: `person`, `grant:<id>` or
    /// `policy:<id>@<revision>` (APR-AREQ9, APR-AREQ11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_by: Option<String>,
    /// The current revision of the capability policy the step's workspace
    /// reads, on the answers the server gives an agent or its gateway
    /// (APR-AREQ11), so a change is noticed at the next exchange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_revision: Option<u64>,
    /// The audit trail.
    #[serde(default)]
    pub audit: Vec<ApprovalAuditEntry>,
    /// Links.
    pub links: ApprovalRequestLinks,
}

/// Body of `POST /api/v1/approval-requests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateApprovalRequest {
    /// The category whose grant decides it.
    pub category: String,
    /// What will happen.
    pub step: ApprovalStep,
    /// What the agent gathered.
    #[serde(default)]
    pub evidence: Vec<ApprovalEvidence>,
    /// The task raising it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The session to park and resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// A live page prepared up to the person's step (APR-AREQ3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<ApprovalSurface>,
    /// When it expires (ISO 8601). Required: a request that waits for ever
    /// holds a session for ever.
    pub expires_at: String,
}

/// The decision a person takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalVerdict {
    /// Approve, with `editedText` to edit a text step first.
    Approve,
    /// Reject, with a `reason`.
    Reject,
}

/// Body of `POST /api/v1/approval-requests/{id}/decision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalDecisionRequest {
    /// Approve or reject.
    pub decision: ApprovalVerdict,
    /// The text to send instead of the agent's: an edit-and-approve. Only
    /// for an approval of a step that has text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_text: Option<String>,
    /// Why, for a rejection (required) or an approval (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Body of `POST /api/v1/approval-requests/{id}/withdraw`; for a granted step in
/// its cancel window this is the cancellation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WithdrawApprovalRequest {
    /// Why it is withdrawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response of `POST /api/v1/approval-requests/{id}/decision-challenge`: a
/// single-use challenge an enrolled front-end has its platform sign to decide
/// the request (`specs/Interactive-Login-Requests.md` APR-AREQ12). It is bound
/// to the request and to the decision it was asked for (the body of the
/// challenge request: `decision`, `editedText`, `reason`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DecisionChallenge {
    /// The challenge, base64url; sent back in `Ah-Decision-Challenge`.
    pub challenge: String,
    /// When it stops being accepted (ISO 8601, UTC): five minutes from now.
    pub expires_at: String,
    /// The bytes the platform signs (ECDSA P-256 with SHA-256), base64url:
    /// `ah-approval-decision-v1`, the request id, the challenge and the
    /// SHA-256 of the decision, one per line. The signature (DER or the
    /// 64-byte `r || s`, base64url) goes in `Ah-Decision-Signature`.
    pub signed_message: String,
}

/// Body of `POST /api/v1/approval-front-ends`: enrol a front-end to decide
/// approval requests itself (APR-AREQ12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EnrolApprovalFrontEnd {
    /// Its name (`codetracer`): 1..=64 ASCII letters, digits, `-`, `_`, `.`.
    pub name: String,
    /// The public half of its decision key, held in its platform's key store:
    /// a P-256 point, uncompressed SEC1, base64url.
    pub public_key: String,
}

/// An enrolled approval front-end (APR-AREQ12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalFrontEnd {
    /// Its name.
    pub name: String,
    /// The person who enrolled it; its decisions are that person's.
    pub enrolled_by: String,
    /// When it was enrolled.
    pub enrolled_at: String,
    /// When it last decided a request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    /// When it was revoked; a revoked front-end's decisions are refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<String>,
}

/// Response of `GET /api/v1/approval-front-ends`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalFrontEndList {
    /// The organization's front-ends, revoked ones included, by name.
    pub front_ends: Vec<ApprovalFrontEnd>,
}

/// Response of `GET /api/v1/approval-requests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ApprovalRequestList {
    /// The requests, newest first.
    pub items: Vec<ApprovalRequest>,
    /// How many.
    pub total: i64,
}

/// Query of the approval request list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalListQuery {
    /// Only this status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Only this session's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

// =============================================================================
// Session capabilities (APR-AREQ4)
// =============================================================================

/// The default cancel window of a granted step, in seconds, when a grant names
/// none. A window of `0` is valid but is never this default.
pub const DEFAULT_CANCEL_WINDOW_SECONDS: u64 = 600;

/// A kind of step a session can be granted the right to take alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Solve a site's captcha through a solver service.
    SolveCaptcha,
    /// Message counterparties the grant names.
    MessageApproved,
    /// Message any counterparty.
    MessageNew,
    /// Accept an offer or commit to a seller.
    AcceptOffer,
    /// Accept a hosting provider's server-transfer token.
    AcceptTransferToken,
    /// Make a payment.
    Pay,
    /// Sign a contract.
    Sign,
}

impl Capability {
    /// Every capability.
    pub const ALL: [Capability; 7] = [
        Capability::SolveCaptcha,
        Capability::MessageApproved,
        Capability::MessageNew,
        Capability::AcceptOffer,
        Capability::AcceptTransferToken,
        Capability::Pay,
        Capability::Sign,
    ];

    /// The Organizational-Context category a person needs to grant it: the
    /// category an approval of the same step needs (APR-AREQ2).
    pub fn category(self) -> RequestCategory {
        match self {
            Capability::SolveCaptcha | Capability::MessageApproved | Capability::MessageNew => {
                RequestCategory::PublicationApprove
            }
            Capability::AcceptOffer | Capability::AcceptTransferToken | Capability::Pay => {
                RequestCategory::SpendApprove
            }
            Capability::Sign => RequestCategory::LegalApprove,
        }
    }

    /// The capabilities that can cover a step of `kind`.
    pub fn covering(kind: ApprovalStepKind) -> &'static [Capability] {
        match kind {
            ApprovalStepKind::Message => &[Capability::MessageApproved, Capability::MessageNew],
            ApprovalStepKind::Offer => &[Capability::AcceptOffer],
            ApprovalStepKind::Transfer => &[Capability::AcceptTransferToken],
            ApprovalStepKind::Payment => &[Capability::Pay],
            ApprovalStepKind::Contract => &[Capability::Sign],
            ApprovalStepKind::Captcha => &[Capability::SolveCaptcha],
            // Trusting a pack's code is a person's review (SITE-AREQ3).
            ApprovalStepKind::SitePack
            | ApprovalStepKind::SitePackPromotion
            | ApprovalStepKind::SitePackPublication => &[],
            // An Extension's setup plan is the person's decision
            // (Extensions.md § `[setup]`, condition 1).
            ApprovalStepKind::SetupPlan => &[],
        }
    }
}

/// A spending cap over a trailing period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PeriodCap {
    /// The most a session may commit in the period, in minor units.
    pub max_minor: u64,
    /// The length of the trailing period, in seconds.
    pub window_seconds: u64,
}

/// The limits of a grant, and, in a policy's ceiling, the bounds a grant's
/// limits must stay within. An empty list or an absent cap is "no limit of that
/// kind" in a ceiling and "unrestricted by this grant" in a grant, except that
/// a grant for [`Capability::MessageApproved`] must name its counterparties.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityLimits {
    /// The most one step may commit, in minor units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_step_minor: Option<u64>,
    /// The most that may be committed over a trailing period.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_cap: Option<PeriodCap>,
    /// The currency the caps are in; a step in another currency is not covered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// Counterparties, payees or sellers the grant covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counterparties: Vec<String>,
    /// Sites the grant covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<String>,
    /// Message templates the grant covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<String>,
}

/// One capability a session is to hold, as a grant request or a default or
/// profile entry asks for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GrantSpec {
    /// The capability.
    pub capability: Capability,
    /// Its limits.
    #[serde(default)]
    pub limits: CapabilityLimits,
    /// Seconds a granted step waits, announced in the inbox, before it
    /// happens. Absent: [`DEFAULT_CANCEL_WINDOW_SECONDS`]. `0` runs at once and
    /// is not announced in the inbox (it is still audited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_window_seconds: Option<u64>,
    /// When it ends (ISO 8601). Absent in a default or profile entry means a
    /// grant made from it ends `durationSeconds` after it is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// For a default or profile entry without `expiresAt`: how long a grant
    /// made from it lasts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u64>,
    /// Narrow a default away: the session holds nothing of this capability.
    #[serde(default)]
    pub deny: bool,
}

impl GrantSpec {
    /// The cancel window in force.
    pub fn window_seconds(&self) -> u64 {
        self.cancel_window_seconds.unwrap_or(DEFAULT_CANCEL_WINDOW_SECONDS)
    }
}

/// What a policy allows of one capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CeilingEntry {
    /// The capability.
    pub capability: Capability,
    /// The bounds on a grant's limits.
    #[serde(default)]
    pub limits: CapabilityLimits,
    /// A grant's cancel window may not be shorter than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cancel_window_seconds: Option<u64>,
    /// A grant may not last longer than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_seconds: Option<u64>,
}

/// Where a policy applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PolicyScope {
    /// The organization's cap on what may be granted at all.
    Org,
    /// The workspace's ceiling and defaults for its sessions.
    Workspace,
}

impl PolicyScope {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyScope::Org => "org",
            PolicyScope::Workspace => "workspace",
        }
    }
}

/// A capability policy: what a policy record keeps and the REST API serves
/// (APR-AREQ4, APR-AREQ7 to APR-AREQ11).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityPolicyBody {
    /// What may be granted at all, and within which bounds. Absent from the
    /// ceiling means not grantable.
    #[serde(default)]
    pub ceiling: Vec<CeilingEntry>,
    /// What every session of the workspace holds unless narrowed; each is
    /// clamped to the ceiling. Workspace scope only.
    #[serde(default)]
    pub defaults: Vec<GrantSpec>,
    /// Named sets of grants an operator applies to a session by name.
    #[serde(default)]
    pub profiles: std::collections::BTreeMap<String, Vec<GrantSpec>>,
    /// The approved message templates, by name. A grant limited to templates
    /// covers a message only when Agent Harbor renders it from one of these.
    /// Workspace scope only.
    #[serde(default)]
    pub templates: std::collections::BTreeMap<String, MessageTemplate>,
    /// The preset the entries are added to (APR-AREQ8). Workspace scope only.
    #[serde(default)]
    pub preset: crate::capability_policy::Preset,
    /// The admin's entries, by key (APR-AREQ7). Workspace scope only.
    #[serde(default)]
    pub effects: std::collections::BTreeMap<String, crate::capability_policy::PolicyEntry>,
    /// The organization's cap on the effects a workspace may set
    /// (APR-AREQ9). Organization scope only.
    #[serde(default)]
    pub cap: std::collections::BTreeMap<String, crate::capability_policy::CapEntry>,
}

/// Body of `PUT /api/v1/capability-policy/{scope}`: a field the body leaves
/// out keeps its value; a field it sends replaces the stored one, so an empty
/// list clears it (APR-AREQ11).
//
// It is read from the request's JSON by hand (below), so that the keys whose
// entry names `admitted`, `null` included, are kept
// (`CapabilityPolicyUpdate::admitted_named`): serde reads an entry's
// `"admitted": null` as absent, and the two mean different things to a write
// (`specs/Department-SaaS-Connectors.md` § "Capability sets", "Admitted
// members": a write that does not name `admitted` keeps or fills it, one that
// names it `null` admits nothing). This is a plain comment so that the public
// schema's description of the body stays the body's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityPolicyUpdate {
    /// The ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling: Option<Vec<CeilingEntry>>,
    /// The workspace defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults: Option<Vec<GrantSpec>>,
    /// The profiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profiles: Option<std::collections::BTreeMap<String, Vec<GrantSpec>>>,
    /// The approved templates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub templates: Option<std::collections::BTreeMap<String, MessageTemplate>>,
    /// The preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<crate::capability_policy::Preset>,
    /// The entries, replaced as a whole (`PATCH` changes one at a time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<std::collections::BTreeMap<String, crate::capability_policy::PolicyEntry>>,
    /// The organization cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap: Option<std::collections::BTreeMap<String, crate::capability_policy::CapEntry>>,
    /// Not a field of the body: the keys of `effects` whose entry the request
    /// names `admitted` for, `null` included
    /// ([`crate::capability_policy::admitted_named_by`] over the request's
    /// own `effects`), which the write hands to
    /// [`crate::capability_policy::fill_admitted_on_create`]. Filled when the
    /// body is read; never written and not in the schema.
    #[serde(skip)]
    #[cfg_attr(feature = "utoipa", schema(ignore))]
    pub admitted_named: std::collections::BTreeSet<String>,
}

/// The fields of [`CapabilityPolicyUpdate`] as the request spells them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityPolicyUpdateFields {
    #[serde(default)]
    ceiling: Option<Vec<CeilingEntry>>,
    #[serde(default)]
    defaults: Option<Vec<GrantSpec>>,
    #[serde(default)]
    profiles: Option<std::collections::BTreeMap<String, Vec<GrantSpec>>>,
    #[serde(default)]
    templates: Option<std::collections::BTreeMap<String, MessageTemplate>>,
    #[serde(default)]
    preset: Option<crate::capability_policy::Preset>,
    #[serde(default)]
    effects: Option<std::collections::BTreeMap<String, crate::capability_policy::PolicyEntry>>,
    #[serde(default)]
    cap: Option<std::collections::BTreeMap<String, crate::capability_policy::CapEntry>>,
}

impl<'de> Deserialize<'de> for CapabilityPolicyUpdate {
    /// Read the body as JSON first, note which entries name `admitted`, then
    /// read the fields from it as the derived reader would.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let admitted_named = raw
            .get("effects")
            .map(crate::capability_policy::admitted_named_by)
            .unwrap_or_default();
        let fields: CapabilityPolicyUpdateFields =
            serde_json::from_value(raw).map_err(serde::de::Error::custom)?;
        Ok(Self {
            ceiling: fields.ceiling,
            defaults: fields.defaults,
            profiles: fields.profiles,
            templates: fields.templates,
            preset: fields.preset,
            effects: fields.effects,
            cap: fields.cap,
            admitted_named,
        })
    }
}

impl From<CapabilityPolicyBody> for CapabilityPolicyUpdate {
    /// An update that sets every field to `body`'s.
    fn from(body: CapabilityPolicyBody) -> Self {
        Self {
            ceiling: Some(body.ceiling),
            defaults: Some(body.defaults),
            profiles: Some(body.profiles),
            templates: Some(body.templates),
            preset: Some(body.preset),
            effects: Some(body.effects),
            cap: Some(body.cap),
            admitted_named: std::collections::BTreeSet::new(),
        }
    }
}

impl CapabilityPolicyUpdate {
    /// `current` with the fields this update names replaced.
    pub fn apply_to(self, current: &CapabilityPolicyBody) -> CapabilityPolicyBody {
        CapabilityPolicyBody {
            ceiling: self.ceiling.unwrap_or_else(|| current.ceiling.clone()),
            defaults: self.defaults.unwrap_or_else(|| current.defaults.clone()),
            profiles: self.profiles.unwrap_or_else(|| current.profiles.clone()),
            templates: self.templates.unwrap_or_else(|| current.templates.clone()),
            preset: self.preset.unwrap_or(current.preset),
            effects: self.effects.unwrap_or_else(|| current.effects.clone()),
            cap: self.cap.unwrap_or_else(|| current.cap.clone()),
        }
    }
}

/// Query of the policy routes: which workspace's policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityPolicyQuery {
    /// The workspace (`ws_<ULID>`). Absent: the tenant's default policy,
    /// which every workspace without one of its own uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// A capability policy as the REST API serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityPolicy {
    /// Org or workspace.
    pub scope: PolicyScope,
    /// The workspace whose policy this is; absent for the organization's and
    /// for the tenant default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Whether the workspace asked for has no policy of its own and this is
    /// the tenant default it uses.
    #[serde(default)]
    pub inherited: bool,
    /// The revision, raised by one on each change (APR-AREQ10); a write may
    /// name it in `If-Match`.
    #[serde(default)]
    pub revision: u64,
    /// The policy.
    #[serde(flatten)]
    pub policy: CapabilityPolicyBody,
    /// Its audit trail: changes and refused grants.
    #[serde(default)]
    pub audit: Vec<ApprovalAuditEntry>,
}

/// One use of a policy entry: a step it settled (APR-AREQ9). A period cap
/// counts the uses not cancelled, across all the workspace's sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PolicyUse {
    /// When.
    pub at: String,
    /// The approval request that carried the step.
    pub request_id: String,
    /// The capability it was taken under.
    pub capability: String,
    /// The minor units it committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_minor: Option<u64>,
    /// Whether the step was cancelled; a cancelled use no longer counts.
    #[serde(default)]
    pub cancelled: bool,
}

/// The document a policy record keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityPolicyDocument {
    /// Org or workspace.
    pub scope: PolicyScope,
    /// The workspace (`ws_<ULID>`) this policy is kept for; absent for the
    /// organization's and for the tenant default (every record written before
    /// APR-AREQ11 is that default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The revision.
    #[serde(default)]
    pub revision: u64,
    /// The policy.
    #[serde(flatten)]
    pub policy: CapabilityPolicyBody,
    /// The uses of each entry, by key.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub uses: std::collections::BTreeMap<String, Vec<PolicyUse>>,
    /// The audit trail.
    #[serde(default)]
    pub audit: Vec<ApprovalAuditEntry>,
    /// Whether the one-time fill of the entries written before `admitted`
    /// existed has run for this policy (`specs/Department-SaaS-Connectors.md`
    /// § "Capability sets", "Entries written before `admitted` existed"), or
    /// the policy was created after it. A record written before capability
    /// sets carries none, which reads as `false`. Internal to the server's
    /// record, so it is not in the public schema.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "utoipa", schema(ignore))]
    pub admitted_upgraded: bool,
}

/// One use of a grant: a step it covered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GrantUse {
    /// When.
    pub at: String,
    /// The approval request that carried the step.
    pub request_id: String,
    /// The minor units it committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_minor: Option<u64>,
    /// Whether the step was cancelled; a cancelled use no longer counts
    /// against the period cap.
    #[serde(default)]
    pub cancelled: bool,
}

/// The document a grant record keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityGrantDocument {
    /// What it grants.
    #[serde(flatten)]
    pub spec: GrantSpec,
    /// Who granted it (a person, or `workspace-default`).
    pub granted_by: String,
    /// The profile or `default` it was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Its uses.
    #[serde(default)]
    pub uses: Vec<GrantUse>,
    /// Its audit trail.
    #[serde(default)]
    pub audit: Vec<ApprovalAuditEntry>,
}

/// A granted step waiting out its cancel window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PendingGrant {
    /// The grant that covers the step.
    pub grant_id: String,
    /// The capability it is taken under.
    pub capability: Capability,
    /// When the step runs unless cancelled (ISO 8601).
    pub runs_at: String,
    /// The grants that cover the further categories the request requires
    /// (the signing grant of a lease); their uses are given back with the
    /// main grant's when the step is cancelled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_grant_ids: Vec<String>,
}

/// A step the workspace policy settled, waiting out its cancel window
/// (APR-AREQ9). When the window ends the effect is resolved again before the
/// step runs (APR-AREQ10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PendingPolicy {
    /// The policy record whose entry settled it.
    pub policy_id: String,
    /// The entry that settled it.
    pub settlement: PolicySettlement,
    /// The capabilities the step is taken under.
    pub capabilities: Vec<String>,
    /// The entries a use was recorded on, given back if the step does not
    /// run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<String>,
    /// When it runs unless cancelled (ISO 8601).
    pub runs_at: String,
}

/// Links of a grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CapabilityGrantLinks {
    /// The grant.
    #[serde(rename = "self")]
    pub self_link: String,
    /// Where it is revoked.
    pub revoke: String,
}

/// A capability grant as the REST API serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityGrant {
    /// Its id.
    pub id: String,
    /// `Pending` while in force, `Withdrawn` once revoked, `Expired` once past
    /// its expiry.
    pub status: LoginStatus,
    /// The session it is granted to.
    pub session_id: String,
    /// What it grants.
    #[serde(flatten)]
    pub spec: GrantSpec,
    /// Who granted it.
    pub granted_by: String,
    /// The profile or `default` it was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// When it was made.
    pub created_at: String,
    /// When it was revoked or expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// Its uses.
    #[serde(default)]
    pub uses: Vec<GrantUse>,
    /// Its audit trail.
    #[serde(default)]
    pub audit: Vec<ApprovalAuditEntry>,
    /// Links.
    pub links: CapabilityGrantLinks,
}

/// Body of `POST /api/v1/capability-grants`: grant a session capabilities, by
/// profile name, explicitly, or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateCapabilityGrants {
    /// The session.
    pub session_id: String,
    /// A capability profile of the workspace policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Grants spelled out; they apply after the profile's and replace its
    /// grant of the same capability.
    #[serde(default)]
    pub grants: Vec<GrantSpec>,
}

/// Response of the grant routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CapabilityGrantList {
    /// The grants.
    pub items: Vec<CapabilityGrant>,
    /// How many.
    pub total: i64,
}

/// Query of `GET /api/v1/capability-grants`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapabilityGrantQuery {
    /// Only this session's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Only this status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// Body of `POST /api/v1/capability-grants/{id}/revoke`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RevokeCapabilityGrant {
    /// Why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// -----------------------------------------------------------------------------
// The limits arithmetic, pure so the server and its tests share it.

/// Whether `value` is in `allowed` (case-insensitive, trimmed).
fn listed(allowed: &[String], value: &str) -> bool {
    let wanted = value.trim().to_lowercase();
    allowed.iter().any(|candidate| candidate.trim().to_lowercase() == wanted)
}

impl CapabilityLimits {
    /// Whether these limits cover `step` taken under `capability`, setting
    /// aside the period cap, which depends on the grant's past uses.
    pub fn covers(&self, capability: Capability, step: &ApprovalStep) -> Result<(), String> {
        if !Capability::covering(step.kind).contains(&capability) {
            return Err(format!(
                "{capability:?} does not cover a {:?} step",
                step.kind
            ));
        }
        let counterparty = step.counterparty.as_deref().map(str::trim).filter(|c| !c.is_empty());
        match capability {
            Capability::MessageApproved => {
                if self.counterparties.is_empty() {
                    return Err("a grant to message approved counterparties names none".into());
                }
            }
            // Messaging a new counterparty is any counterparty.
            Capability::MessageNew | Capability::SolveCaptcha => {}
            _ => {}
        }
        if !self.counterparties.is_empty()
            && capability != Capability::MessageNew
            && capability != Capability::SolveCaptcha
            && !counterparty.is_some_and(|c| listed(&self.counterparties, c))
        {
            return Err("the counterparty is outside the grant".into());
        }
        if !self.sites.is_empty() && !step.site.as_deref().is_some_and(|s| listed(&self.sites, s)) {
            return Err("the site is outside the grant".into());
        }
        // A template limit is about who wrote the words: only a message Agent
        // Harbor rendered from the named approved template is covered. The
        // name on text the agent wrote proves nothing.
        if !self.templates.is_empty() {
            let from_covered_template = step.rendered_from_template
                && step.template.as_deref().is_some_and(|t| self.templates.iter().any(|a| a == t));
            if !from_covered_template {
                return Err("the message is not rendered from a template the grant covers".into());
            }
        }
        let capped = self.max_per_step_minor.is_some() || self.period_cap.is_some();
        if capped {
            let Some(amount) = step.amount_minor else {
                return Err("the grant has a cap and the step states no amount".into());
            };
            if let Some(currency) = &self.currency {
                if !step.currency.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(currency)) {
                    return Err("the step is in another currency than the grant's caps".into());
                }
            }
            if self.max_per_step_minor.is_some_and(|max| amount > max) {
                return Err("the amount exceeds the grant's per-step cap".into());
            }
            if self.period_cap.is_some_and(|cap| amount > cap.max_minor) {
                return Err("the amount exceeds the grant's period cap".into());
            }
        }
        Ok(())
    }

    /// Whether these limits stay within `ceiling` (the bounds a policy sets).
    pub fn within(&self, ceiling: &CapabilityLimits) -> Result<(), String> {
        fn subset(what: &str, grant: &[String], ceiling: &[String]) -> Result<(), String> {
            if ceiling.is_empty() {
                return Ok(());
            }
            if grant.is_empty() {
                return Err(format!("the ceiling limits {what}, the grant names none"));
            }
            match grant.iter().find(|g| !listed(ceiling, g)) {
                Some(extra) => Err(format!("{what} '{extra}' is outside the ceiling")),
                None => Ok(()),
            }
        }
        subset(
            "counterparties",
            &self.counterparties,
            &ceiling.counterparties,
        )?;
        subset("sites", &self.sites, &ceiling.sites)?;
        if !ceiling.templates.is_empty() {
            if self.templates.is_empty() {
                return Err("the ceiling limits templates, the grant names none".into());
            }
            if let Some(extra) = self.templates.iter().find(|t| !ceiling.templates.contains(t)) {
                return Err(format!("template '{extra}' is outside the ceiling"));
            }
        }
        if let Some(max) = ceiling.max_per_step_minor {
            match self.max_per_step_minor {
                Some(own) if own <= max => {}
                _ => return Err(format!("the per-step cap must be at most {max}")),
            }
        }
        if let Some(cap) = ceiling.period_cap {
            match self.period_cap {
                // Compare as rates: own.max / own.window <= cap.max / cap.window.
                Some(own)
                    if own.window_seconds > 0
                        && u128::from(own.max_minor) * u128::from(cap.window_seconds)
                            <= u128::from(cap.max_minor) * u128::from(own.window_seconds) => {}
                _ => {
                    return Err(format!(
                        "the period cap must not exceed {} per {} s",
                        cap.max_minor, cap.window_seconds
                    ));
                }
            }
        }
        if let Some(currency) = &ceiling.currency {
            let capped = self.max_per_step_minor.is_some() || self.period_cap.is_some();
            if capped && !self.currency.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(currency))
            {
                return Err(format!("the caps must be in {currency}"));
            }
        }
        Ok(())
    }
}
