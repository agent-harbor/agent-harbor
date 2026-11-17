// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prepared compute orders (`specs/Fleet-Balance/Compute-Remedies.md` § 7,
//! FBAL-AREQ9; milestone AQ8 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! An acquisition review's recommendation to buy, colocate or lease a machine
//! becomes an approval request (`handlers/approvals.rs`) that carries a
//! [`PreparedOrder`]:
//!
//! - **Preparing** ([`build_order`], [`order_step`], [`order_evidence`]): pure
//!   functions from the recommendation, the organization's compute acquisition
//!   document and the order's expiry to the order and the approval step a
//!   person completes, or a session holding the payment capability (and, for
//!   a contract or a lease, the signing capability), within their caps. The delivery or hosting details are read from the acquisition
//!   document by the server ([`AcquisitionDocument::parse`]), never taken from
//!   the agent, so an agent that pays under a grant cannot choose where the
//!   machine goes.
//! - **Verifying** ([`verify_orders_on_enrollment`]): when an executor
//!   connects, the approved orders whose lines it matches
//!   ([`apply_enrollment`]) record the match; an order is *verified* when every
//!   machine line has all its executors. An executor counts for one line of
//!   one order, once, and only when the organization first issued it an
//!   identity after the order was approved: a machine enrolled before the
//!   approval, or one that merely reconnects, was not bought by the order.
//!
//! The acquisition document is a Markdown file whose sections headed
//! `Delivery details` and `Hosting details` list `- Label: value` bullets, for
//! example:
//!
//! ```text
//! ## Delivery details
//! - Recipient: Example Org Receiving
//! - Address: 1 Example Street, Example City
//! ```

use std::collections::{BTreeSet, HashMap};

use ah_domain_types::executor_features::FeatureDescriptor;
use ah_local_db::{
    Database, LoginRequestFilter, LoginRequestRecord, LoginRequestStore, LoginStatus as DbStatus,
    RequestKind, TenantContext,
};
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{
    AcquisitionKind, AcquisitionRecommendation, ApprovalCompletion, ApprovalDecisionRecord,
    ApprovalDetail, ApprovalDocument, ApprovalEvidence, ApprovalOutcome, ApprovalStep,
    ApprovalStepKind, ApprovalSurface, EnrollmentMatch, ExecutorExpectation, OrderLine,
    PreparedOrder,
};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};

/// The most lines an order carries.
pub const MAX_ORDER_LINES: usize = 50;
/// The most of one line.
pub const MAX_LINE_QUANTITY: u32 = 1_000;
/// The longest text of one field of an order.
const MAX_TEXT_CHARS: usize = 500;
/// The most details one section of the acquisition document yields.
const MAX_DETAILS: usize = 20;
/// The largest acquisition document read, in bytes.
pub const MAX_DOCUMENT_BYTES: u64 = 256 * 1024;

// =============================================================================
// The acquisition document
// =============================================================================

/// The part of the organization's compute acquisition document an order
/// needs: where a machine is delivered or hosted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcquisitionDocument {
    /// The document's file name (shown on the order; never its full path).
    pub name: String,
    /// The `Delivery details` section.
    pub delivery: Vec<ApprovalDetail>,
    /// The `Hosting details` section.
    pub hosting: Vec<ApprovalDetail>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Other,
    Delivery,
    Hosting,
}

impl AcquisitionDocument {
    /// Read the details sections of `markdown`. A bullet of a details section
    /// that is not `Label: value`, or whose text is too long or holds a
    /// control character, is an error naming it, so a document that does not
    /// say what an order will carry is refused rather than half read.
    pub fn parse(name: &str, markdown: &str) -> Result<Self, String> {
        let mut document = AcquisitionDocument {
            name: name.to_string(),
            ..Default::default()
        };
        let mut section = Section::Other;
        let mut in_fence = false;
        for line in markdown.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }
            if let Some(heading) = trimmed.strip_prefix('#') {
                let heading = heading.trim_start_matches('#').trim().trim_end_matches(':');
                section = match heading.to_ascii_lowercase().as_str() {
                    "delivery details" => Section::Delivery,
                    "hosting details" => Section::Hosting,
                    _ => Section::Other,
                };
                continue;
            }
            if section == Section::Other {
                continue;
            }
            let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* "))
            else {
                continue;
            };
            let (label, value) = item.split_once(':').ok_or_else(|| {
                format!(
                    "a details bullet of the acquisition document is not 'Label: value': '{item}'"
                )
            })?;
            let (label, value) = (label.trim(), value.trim());
            if label.is_empty() || value.is_empty() {
                return Err(format!(
                    "a details bullet of the acquisition document has an empty label or value: '{item}'"
                ));
            }
            check_text("acquisition document detail", label)?;
            check_text("acquisition document detail", value)?;
            let detail = ApprovalDetail {
                label: label.to_string(),
                value: value.to_string(),
            };
            let target = if section == Section::Delivery {
                &mut document.delivery
            } else {
                &mut document.hosting
            };
            if target.len() >= MAX_DETAILS {
                return Err(format!(
                    "the acquisition document lists more than {MAX_DETAILS} details in one section"
                ));
            }
            target.push(detail);
        }
        Ok(document)
    }
}

/// Text of an order: one line, bounded, no control characters.
fn check_text(what: &str, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(format!("{what} cannot be empty"));
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(format!("{what} is longer than {MAX_TEXT_CHARS} characters"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("{what} holds a control character"));
    }
    Ok(())
}

// =============================================================================
// Preparing the order
// =============================================================================

/// The categories a person needs to complete an order of `recommendation`:
/// `spend.approve`, and `legal.approve` too for a contract or a lease
/// (FBAL-AREQ9).
pub fn required_categories(recommendation: &AcquisitionRecommendation) -> Vec<RequestCategory> {
    let mut required = vec![RequestCategory::SpendApprove];
    if recommendation.kind.is_contract() || recommendation.contract {
        required.push(RequestCategory::LegalApprove);
    }
    required
}

/// Prepare the order of `recommendation` from `document`, lapsing at
/// `expires_at` (already validated as ISO 8601 and in the future), judged on
/// `today` (a price read after today is refused).
pub fn build_order(
    recommendation: &AcquisitionRecommendation,
    document: &AcquisitionDocument,
    expires_at: &str,
    today: NaiveDate,
) -> Result<PreparedOrder, String> {
    check_text("review id", &recommendation.review_id)?;
    check_text("vendor name", &recommendation.vendor.name)?;
    let site = recommendation.vendor.site.trim();
    check_text("vendor site", site)?;
    if site.chars().any(char::is_whitespace) {
        return Err("the vendor site cannot hold whitespace".to_string());
    }
    let currency = recommendation.currency.trim();
    if currency.len() != 3 || !currency.chars().all(|c| c.is_ascii_uppercase()) {
        return Err(format!(
            "currency must be a three-letter ISO 4217 code in capitals; got '{currency}'"
        ));
    }
    if recommendation.lines.is_empty() {
        return Err("an order needs at least one line".to_string());
    }
    if recommendation.lines.len() > MAX_ORDER_LINES {
        return Err(format!("an order has at most {MAX_ORDER_LINES} lines"));
    }

    let mut lines = Vec::with_capacity(recommendation.lines.len());
    let mut total: u64 = 0;
    let mut adds_machine = false;
    for (index, line) in recommendation.lines.iter().enumerate() {
        let at = |what: &str| format!("line {}: {what}", index + 1);
        check_text(&at("description"), &line.description)?;
        check_text(&at("price source"), &line.price_source)?;
        if line.quantity == 0 || line.quantity > MAX_LINE_QUANTITY {
            return Err(at(&format!("quantity must be 1 to {MAX_LINE_QUANTITY}")));
        }
        if line.unit_price_minor == 0 {
            return Err(at("a price must be above zero"));
        }
        let as_of = NaiveDate::parse_from_str(line.price_as_of.trim(), "%Y-%m-%d")
            .map_err(|_| at("the price date must be YYYY-MM-DD"))?;
        if as_of > today {
            return Err(at("the price date is in the future"));
        }
        if let Some(expect) = &line.expect {
            if expect.is_empty() {
                return Err(at("an executor expectation must set at least one field"));
            }
            for field in [&expect.os, &expect.arch].into_iter().flatten() {
                check_text(&at("executor expectation"), field)?;
            }
            adds_machine = true;
        }
        let line_total = u64::from(line.quantity)
            .checked_mul(line.unit_price_minor)
            .ok_or_else(|| at("the line total overflows"))?;
        total = total.checked_add(line_total).ok_or("the order total overflows")?;
        lines.push(OrderLine {
            description: line.description.trim().to_string(),
            quantity: line.quantity,
            unit_price_minor: line.unit_price_minor,
            line_total_minor: line_total,
            price_source: line.price_source.trim().to_string(),
            price_as_of: as_of.format("%Y-%m-%d").to_string(),
            expect: line.expect.clone(),
        });
    }
    if !adds_machine {
        return Err(
            "no line says which machine it adds (expect): an order that adds no compute cannot be verified"
                .to_string(),
        );
    }

    // Where the machine goes is the organization's, from its own document.
    let (delivery, hosting) = match recommendation.kind {
        AcquisitionKind::Buy => (document.delivery.clone(), Vec::new()),
        AcquisitionKind::Colocate => (Vec::new(), document.hosting.clone()),
        AcquisitionKind::Lease => (document.delivery.clone(), document.hosting.clone()),
    };
    let needed = match recommendation.kind {
        AcquisitionKind::Buy => "delivery details",
        AcquisitionKind::Colocate => "hosting details",
        AcquisitionKind::Lease => "delivery or hosting details",
    };
    if delivery.is_empty() && hosting.is_empty() {
        return Err(format!(
            "the compute acquisition document '{}' lists no {needed}; add them under a '{}' section",
            document.name,
            if recommendation.kind == AcquisitionKind::Colocate {
                "Hosting details"
            } else {
                "Delivery details"
            }
        ));
    }

    Ok(PreparedOrder {
        review_id: recommendation.review_id.trim().to_string(),
        kind: recommendation.kind,
        vendor: ah_rest_api_contract::Vendor {
            name: recommendation.vendor.name.trim().to_string(),
            site: site.to_string(),
        },
        currency: currency.to_string(),
        lines,
        total_minor: total,
        delivery,
        hosting,
        document: document.name.clone(),
        expires_at: expires_at.to_string(),
        requires: required_categories(recommendation)
            .into_iter()
            .map(|category| category.as_str().to_string())
            .collect(),
        verification: Default::default(),
    })
}

/// The approval step of `order`: a payment to the vendor for the order's
/// total, carrying every line, price, source and date and the delivery or
/// hosting details, so the person (or the grant that covers it) judges exactly
/// what will be bought.
pub fn order_step(order: &PreparedOrder) -> ApprovalStep {
    let mut details = vec![ApprovalDetail {
        label: "order".into(),
        value: format!("{:?} from {}", order.kind, order.vendor.name).to_lowercase(),
    }];
    for (index, line) in order.lines.iter().enumerate() {
        details.push(ApprovalDetail {
            label: format!("line {}", index + 1),
            value: format!(
                "{} x {} at {} {} minor units each ({}, read {})",
                line.quantity,
                line.description,
                line.unit_price_minor,
                order.currency,
                line.price_source,
                line.price_as_of,
            ),
        });
    }
    details.extend(order.delivery.iter().map(|d| ApprovalDetail {
        label: format!("delivery: {}", d.label),
        value: d.value.clone(),
    }));
    details.extend(order.hosting.iter().map(|d| ApprovalDetail {
        label: format!("hosting: {}", d.label),
        value: d.value.clone(),
    }));
    details.push(ApprovalDetail {
        label: "document".into(),
        value: order.document.clone(),
    });
    details.push(ApprovalDetail {
        label: "expires".into(),
        value: order.expires_at.clone(),
    });
    details.push(ApprovalDetail {
        label: "needs".into(),
        value: order.requires.join(" and "),
    });
    ApprovalStep {
        kind: ApprovalStepKind::Payment,
        summary: format!(
            "Order from {}: {} line(s), {} minor units of {}",
            order.vendor.name,
            order.lines.len(),
            order.total_minor,
            order.currency
        ),
        counterparty: Some(order.vendor.name.clone()),
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: None,
        details,
        site: Some(order.vendor.site.clone()),
        amount_minor: Some(order.total_minor),
        currency: Some(order.currency.clone()),
    }
}

/// The evidence of `order`: the review it came from and where each price was
/// read.
pub fn order_evidence(order: &PreparedOrder) -> Vec<ApprovalEvidence> {
    let mut evidence = vec![ApprovalEvidence {
        kind: "review".into(),
        label: "Acquisition review".into(),
        reference: Some(order.review_id.clone()),
        excerpt: None,
    }];
    evidence.extend(
        order.lines.iter().enumerate().map(|(index, line)| ApprovalEvidence {
            kind: "price".into(),
            label: format!("Price of line {}", index + 1),
            reference: Some(line.price_source.clone()),
            excerpt: Some(format!("{} read {}", line.description, line.price_as_of)),
        }),
    );
    evidence
}

/// The surface the order is completed on, when the recommendation prepared a
/// checkout page: completed by the person's confirmation, or, for an order
/// that needs `spend.approve` alone and names its confirmation page, by Agent
/// Harbor verifying that the surface reached that page (Compute-Remedies.md
/// § 7). The verified completion records no person's decision and no grant's,
/// and reaching a page is not `legal.approve`, so an order that also needs
/// `legal.approve` cannot name one, whatever the session's grants (a `sign`
/// grant covers it on the grant's own authority, not on a page reached); nor
/// can an order without a checkout page, which has no surface to reach it.
pub fn order_surface(
    recommendation: &AcquisitionRecommendation,
) -> Result<Option<ApprovalSurface>, String> {
    let confirmation = recommendation
        .confirmation_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty());
    if confirmation.is_some() {
        if required_categories(recommendation).len() > 1 {
            return Err(
                "an order that also needs legal.approve is completed by a person's confirmation, \
                 not by its confirmation page (confirmationUrl)"
                    .to_string(),
            );
        }
        if recommendation.checkout_url.is_none() {
            return Err(
                "a confirmation page (confirmationUrl) is reached from the prepared checkout page \
                 (checkoutUrl)"
                    .to_string(),
            );
        }
    }
    Ok(
        recommendation.checkout_url.as_ref().map(|url| ApprovalSurface {
            url: url.clone(),
            completion: match confirmation {
                Some(url) => ApprovalCompletion::PageUrlStartsWith {
                    url: url.to_string(),
                },
                None => ApprovalCompletion::PersonConfirms,
            },
            payment_method: recommendation.payment_method.clone(),
        }),
    )
}

// =============================================================================
// Verifying by enrollment
// =============================================================================

/// What the server knows of an executor that has just connected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutorFacts {
    /// The executor's id, bound to its verified identity.
    pub executor_id: String,
    /// Operating system family it reported, lowercase.
    pub os: Option<String>,
    /// CPU architecture it reported.
    pub arch: Option<String>,
    /// Logical CPU cores it reported.
    pub cpu_cores: Option<u32>,
    /// Total physical memory it reported, in MiB.
    pub memory_mib: Option<u64>,
    /// When the organization enrolled the executor: the first SVID it issued
    /// to it, from the issuance store, never from the executor's claim
    /// (`ah_local_db::IssuedSvidStore::first_issued_at_for_tenant_and_vm`).
    /// `None`: unknown, and the executor verifies nothing.
    pub enrolled_at: Option<DateTime<Utc>>,
}

impl ExecutorFacts {
    /// The facts of a `Hello`: its `os` and `arch` labels, or the family and
    /// architecture of its `os.*` feature; the logical cores and total memory
    /// of that feature's `cpu_cores` and `memory_mib` attributes (the `os`
    /// probe, `ah-executor-features/src/probes/os.rs`), or of the `cpu` and
    /// `memory_mib` (`memory_mb`, `memory_gib`) resources an executor may
    /// report instead. What it does not report stays unknown, and a line that
    /// expects it does not match.
    pub fn from_hello(
        executor_id: &str,
        labels: &HashMap<String, String>,
        resources: &HashMap<String, String>,
        features: &[FeatureDescriptor],
        enrolled_at: Option<DateTime<Utc>>,
    ) -> Self {
        let os_attribute = |key: &str| {
            features
                .iter()
                .filter(|feature| feature.name.as_str().starts_with("os."))
                .find_map(|feature| feature.attributes.get(key))
        };
        let probed = |key: &str| os_attribute(key).and_then(|v| v.as_str()).map(str::to_string);
        // A count, from a JSON number or a decimal string; anything else is
        // not reported.
        let probed_count = |key: &str| {
            os_attribute(key).and_then(|v| {
                v.as_u64().or_else(|| v.as_str().and_then(|text| text.trim().parse().ok()))
            })
        };
        let number = |key: &str| resources.get(key).and_then(|v| v.trim().parse::<u64>().ok());
        let memory_mib = number("memory_mib")
            .or_else(|| number("memory_mb"))
            .or_else(|| number("memory_gib").and_then(|gib| gib.checked_mul(1024)))
            .or_else(|| probed_count("memory_mib"))
            .filter(|mib| *mib > 0);
        Self {
            executor_id: executor_id.to_string(),
            os: labels
                .get("os")
                .cloned()
                .or_else(|| probed("family"))
                .map(|v| v.trim().to_lowercase())
                .filter(|v| !v.is_empty()),
            arch: labels
                .get("arch")
                .cloned()
                .or_else(|| probed("arch"))
                .map(|v| v.trim().to_lowercase())
                .filter(|v| !v.is_empty()),
            cpu_cores: number("cpu")
                .or_else(|| probed_count("cpu_cores"))
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0),
            memory_mib,
            enrolled_at,
        }
    }
}

/// The share of a line's memory a machine may report less of and still match
/// it, in percent. A line names the memory a machine is sold with; the
/// operating system reports its total usable memory, less what firmware,
/// integrated graphics and the kernel reserve at boot (`MemTotal` on Linux,
/// `ullTotalPhys` on Windows), typically one to five percent. Six percent
/// admits that and still refuses the next size down (240 GiB is 6.25% short
/// of 256 GiB).
pub const MEMORY_RESERVE_ALLOWANCE_PERCENT: u64 = 6;

/// Whether `reported_mib` of total memory satisfies a line wanting
/// `wanted_gib`, within [`MEMORY_RESERVE_ALLOWANCE_PERCENT`].
fn memory_satisfies(wanted_gib: u32, reported_mib: u64) -> bool {
    let wanted_mib = u128::from(wanted_gib) * 1024;
    u128::from(reported_mib) * 100
        >= wanted_mib * u128::from(100 - MEMORY_RESERVE_ALLOWANCE_PERCENT)
}

/// Whether `facts` satisfy every field `expect` sets.
pub fn expectation_matches(expect: &ExecutorExpectation, facts: &ExecutorFacts) -> bool {
    let same = |wanted: &Option<String>, got: &Option<String>| match wanted {
        None => true,
        Some(wanted) => got.as_deref().is_some_and(|got| got.eq_ignore_ascii_case(wanted.trim())),
    };
    let at_least = |wanted: Option<u32>, got: Option<u32>| match wanted {
        None => true,
        Some(wanted) => got.is_some_and(|got| got >= wanted),
    };
    let memory = match expect.min_memory_gib {
        None => true,
        Some(wanted) => facts.memory_mib.is_some_and(|got| memory_satisfies(wanted, got)),
    };
    !expect.is_empty()
        && same(&expect.os, &facts.os)
        && same(&expect.arch, &facts.arch)
        && at_least(expect.min_cpu_cores, facts.cpu_cores)
        && memory
}

/// Record `facts` on `order` when its executor matches a machine line that
/// still wants one, and mark the order verified when every machine line has
/// all its executors. `at` is the time of the match. Returns whether the order
/// changed. An executor already matched to this order is not matched again.
pub fn apply_enrollment(order: &mut PreparedOrder, facts: &ExecutorFacts, at: &str) -> bool {
    let Some(index) = matching_line(order, facts) else {
        return false;
    };
    order.verification.matches.push(EnrollmentMatch {
        executor_id: facts.executor_id.clone(),
        line: index,
        at: at.to_string(),
    });
    if order_is_fulfilled(order) {
        order.verification.verified_at = Some(at.to_string());
    }
    true
}

/// The first machine line of `order` that still wants an executor and whose
/// expectation `facts` satisfy; `None` when the order is verified, already
/// holds this executor, or has no such line.
fn matching_line(order: &PreparedOrder, facts: &ExecutorFacts) -> Option<usize> {
    if order.verification.is_verified()
        || order.verification.matches.iter().any(|m| m.executor_id == facts.executor_id)
    {
        return None;
    }
    order.lines.iter().enumerate().find_map(|(index, line)| {
        let expect = line.expect.as_ref()?;
        let have = order.verification.matches.iter().filter(|m| m.line == index).count();
        (have < line.quantity as usize && expectation_matches(expect, facts)).then_some(index)
    })
}

/// Whether every machine line of `order` has all its executors.
fn order_is_fulfilled(order: &PreparedOrder) -> bool {
    order.lines.iter().enumerate().all(|(index, line)| {
        line.expect.is_none()
            || order.verification.matches.iter().filter(|m| m.line == index).count()
                >= line.quantity as usize
    })
}

/// When the order was approved: the request is `Completed` with an approving
/// decision (a person's, or a payment grant's within its caps). `None` for a
/// pending, rejected, expired or withdrawn order, which bought nothing.
fn approved_at(record: &LoginRequestRecord, document: &ApprovalDocument) -> Option<DateTime<Utc>> {
    if record.status != DbStatus::Completed {
        return None;
    }
    match &document.decision {
        Some(ApprovalDecisionRecord {
            outcome: ApprovalOutcome::Approved,
            decided_at,
            ..
        }) => parse_instant(decided_at),
        _ => None,
    }
}

/// Whether `facts` describe a machine the order approved at `approved_at`
/// could have bought: one the organization enrolled no earlier than the
/// second of the approval (issuances are recorded to the second). A machine
/// enrolled before it, or of unknown enrollment, did not come from the order.
fn enrolled_since(facts: &ExecutorFacts, approved_at: DateTime<Utc>) -> bool {
    facts
        .enrolled_at
        .is_some_and(|enrolled| enrolled.timestamp() >= approved_at.timestamp())
}

/// Whether the order of `record` takes a match for `facts`: approved, and the
/// executor enrolled since.
fn order_takes(
    record: &LoginRequestRecord,
    document: &ApprovalDocument,
    facts: &ExecutorFacts,
) -> bool {
    approved_at(record, document).is_some_and(|approved| enrolled_since(facts, approved))
}

/// What an enrolling executor may count for: `None` when an order already
/// holds it (one executor is one machine), otherwise the orders, of
/// `(id, approved_at, order)` listed oldest first, that are approved, not yet
/// verified and approved no later than the executor enrolled.
fn open_orders<T>(
    orders: Vec<(T, Option<DateTime<Utc>>, PreparedOrder)>,
    facts: &ExecutorFacts,
) -> Option<Vec<(T, PreparedOrder)>> {
    let mut taken: BTreeSet<String> = BTreeSet::new();
    let mut candidates = Vec::new();
    for (id, approved, order) in orders {
        taken.extend(order.verification.matches.iter().map(|m| m.executor_id.clone()));
        if approved.is_some_and(|approved| enrolled_since(facts, approved))
            && !order.verification.is_verified()
        {
            candidates.push((id, order));
        }
    }
    (!taken.contains(&facts.executor_id)).then_some(candidates)
}

/// An executor connected to `tenant`'s organization: record it on the first
/// approved order it matches and return the ids of the approval requests that
/// became verified. Called from the executor gateway on every admitted
/// connection; an executor enrolled before an order was approved, or whose
/// enrollment is unknown, verifies nothing for it.
///
/// Orders are visited oldest first and an executor counts for one line of one
/// order, once. An order is changed inside the store's own transaction
/// (`update_approval`), which re-checks that it is approved and that the line
/// still wants an executor, so two machines enrolling together cannot both
/// take the last place of a line.
pub async fn verify_orders_on_enrollment(
    db: &Database,
    tenant: &TenantContext,
    facts: &ExecutorFacts,
) -> ah_local_db::Result<Vec<String>> {
    if facts.enrolled_at.is_none() || facts.executor_id.trim().is_empty() {
        return Ok(Vec::new());
    }
    let store = LoginRequestStore::new(db, tenant);
    let mut rows = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::Approval),
            status: Some(DbStatus::Completed),
            ..Default::default()
        })
        .await?;
    rows.reverse(); // oldest first
    let orders = rows
        .iter()
        .filter_map(|row| {
            let document = stored_document(row).ok()?;
            let approved = approved_at(row, &document);
            Some((row.id, approved, *document.order?))
        })
        .collect();
    // An executor is one machine: when an order already took it, no other does.
    let Some(candidates) = open_orders(orders, facts) else {
        return Ok(Vec::new());
    };

    let mut verified = Vec::new();
    for (id, _) in candidates {
        let at = timestamp_now();
        let mut changed = false;
        let mut newly_verified = false;
        let updated = store
            .update_approval(id, |current, stored| {
                let mut document: ApprovalDocument = serde_json::from_value(stored.clone())
                    .map_err(|error| ah_local_db::Error::generic(error.to_string()))?;
                // Re-read inside the transaction: only an approved order, still
                // short of its machines, takes a match.
                if !order_takes(current, &document, facts) {
                    return Ok(None);
                }
                let Some(order) = document.order.as_mut() else {
                    return Ok(None);
                };
                changed = apply_enrollment(order, facts, &at);
                newly_verified = changed && order.verification.is_verified();
                if changed {
                    crate::handlers::approvals::set_field(stored, "order", order)?;
                }
                Ok(None)
            })
            .await?;
        if changed {
            // One executor is one machine: it does not go on to the next order.
            if newly_verified {
                verified.push(updated.id.0.to_string());
            }
            break;
        }
    }
    Ok(verified)
}

/// [`verify_orders_on_enrollment`] on hosted PostgreSQL, where the gateway runs
/// on its own login: that login holds nothing on `login_requests` and cannot
/// sign an organization context, so it lists `org_id`'s approved orders and
/// records a match only through its two SECURITY DEFINER functions
/// ([`ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION`],
/// [`ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION`]). The
/// choice of order and line is the same as on SQLite ([`open_orders`],
/// [`matching_line`]); the recorder re-checks, on the locked row, that the
/// order is approved and unverified, that the line still wants a machine and
/// that no order holds the executor, so a lost race records nothing and the
/// next candidate is tried.
pub async fn verify_orders_on_enrollment_hosted(
    db: &Database,
    org_id: &str,
    facts: &ExecutorFacts,
) -> ah_local_db::Result<Vec<String>> {
    if facts.enrolled_at.is_none() || facts.executor_id.trim().is_empty() {
        return Ok(Vec::new());
    }
    let listed = ah_local_db::hosted_compute_orders_for_enrollment(db.pool(), org_id).await?;
    let orders = listed
        .into_iter()
        .filter_map(|row| {
            let order: PreparedOrder = serde_json::from_str(row.order.as_deref()?).ok()?;
            let approved = row.approved_at.as_deref().and_then(parse_instant);
            Some((row.request_id, approved, order))
        })
        .collect();
    let Some(candidates) = open_orders(orders, facts) else {
        return Ok(Vec::new());
    };
    for (request_id, order) in candidates {
        let Some(line) = matching_line(&order, facts) else {
            continue;
        };
        let line = i32::try_from(line)
            .map_err(|_| ah_local_db::Error::generic("an order line index overflows"))?;
        let recorded = ah_local_db::hosted_record_compute_order_enrollment(
            db.pool(),
            org_id,
            &facts.executor_id,
            request_id,
            line,
            &timestamp_now(),
        )
        .await?;
        if let Some(verified) = recorded {
            // One executor is one machine: it does not go on to the next order.
            return Ok(if verified {
                vec![request_id.to_string()]
            } else {
                Vec::new()
            });
        }
    }
    Ok(Vec::new())
}

/// [`verify_orders_on_enrollment`] for the gateway: `org_id` is the
/// organization the executor's verified identity authorizes. On hosted
/// PostgreSQL it goes through the gateway's definers
/// ([`verify_orders_on_enrollment_hosted`]). A failure is logged and never
/// refuses or delays the executor, whose connection does not depend on
/// whether an order exists.
pub async fn report_enrollment(db: &Database, org_id: &str, facts: &ExecutorFacts) -> Vec<String> {
    let tenant = match ah_local_db::TenantId::new(org_id) {
        Ok(id) => TenantContext::new(id),
        Err(error) => {
            tracing::debug!(org_id, error = %error, "enrollment is not matched against compute orders");
            return Vec::new();
        }
    };
    let outcome = if db.backend() == ah_local_db::connection::DatabaseBackend::Postgres {
        verify_orders_on_enrollment_hosted(db, tenant.org_id().as_str(), facts).await
    } else {
        verify_orders_on_enrollment(db, &tenant, facts).await
    };
    match outcome {
        Ok(verified) => {
            for request in &verified {
                tracing::info!(
                    target: "ah_audit",
                    event = "compute_order_verified",
                    request_id = %request,
                    executor_id = %facts.executor_id,
                    "an enrolled executor completed a compute order's machines"
                );
            }
            verified
        }
        Err(error) => {
            tracing::warn!(executor_id = %facts.executor_id, error = %error, "compute orders could not be checked against an enrollment");
            Vec::new()
        }
    }
}

/// The approval document of a stored row.
fn stored_document(record: &LoginRequestRecord) -> Result<ApprovalDocument, String> {
    let value = record.approval.clone().ok_or("no approval document")?;
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn timestamp_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Parse an ISO 8601 instant into UTC (for callers that compare expiry).
pub fn parse_instant(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim()).ok().map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{RecommendedLine, Vendor};

    fn document() -> AcquisitionDocument {
        AcquisitionDocument::parse(
            "acquisition.md",
            "# Acquisition\n\nProse.\n\n## Delivery details\n- Recipient: Example Receiving\n- Address: 1 Example Street, Example City\n\n## Hosting details:\n* Facility: Example Colo Hall 1\n\n## Other\n- Not: used\n",
        )
        .unwrap()
    }

    fn recommendation(kind: AcquisitionKind) -> AcquisitionRecommendation {
        AcquisitionRecommendation {
            review_id: "review-1".into(),
            kind,
            vendor: Vendor {
                name: "Vendor One".into(),
                site: "shop.vendor-one.example.test".into(),
            },
            currency: "EUR".into(),
            lines: vec![
                RecommendedLine {
                    description: "Server X, 64 cores, 256 GiB".into(),
                    quantity: 2,
                    unit_price_minor: 400_000,
                    price_source: "listing https://shop.vendor-one.example.test/x".into(),
                    price_as_of: "2026-11-10".into(),
                    expect: Some(ExecutorExpectation {
                        os: Some("linux".into()),
                        arch: Some("x86_64".into()),
                        min_cpu_cores: Some(64),
                        min_memory_gib: Some(256),
                    }),
                },
                RecommendedLine {
                    description: "Rack rails".into(),
                    quantity: 2,
                    unit_price_minor: 5_000,
                    price_source: "listing".into(),
                    price_as_of: "2026-11-10".into(),
                    expect: None,
                },
            ],
            contract: false,
            checkout_url: None,
            payment_method: None,
            confirmation_url: None,
        }
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 14).unwrap()
    }

    fn facts(id: &str, cores: u32, memory: u32) -> ExecutorFacts {
        ExecutorFacts {
            executor_id: id.into(),
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            cpu_cores: Some(cores),
            memory_mib: Some(u64::from(memory) * 1024),
            enrolled_at: Some(Utc::now()),
        }
    }

    #[test]
    fn the_document_yields_its_details_sections_only() {
        let doc = document();
        assert_eq!(doc.delivery.len(), 2);
        assert_eq!(doc.delivery[0].label, "Recipient");
        assert_eq!(doc.hosting.len(), 1);
        assert!(
            AcquisitionDocument::parse("x.md", "## Delivery details\n- no colon here\n").is_err()
        );
        assert!(AcquisitionDocument::parse("x.md", "## Delivery details\n- A: \n").is_err());
        // Bullets inside a fence are examples, not details.
        let fenced =
            AcquisitionDocument::parse("x.md", "## Delivery details\n```\n- A: b\n```\n- C: d\n")
                .unwrap();
        assert_eq!(fenced.delivery.len(), 1);
    }

    #[test]
    fn a_buy_order_carries_delivery_details_prices_and_spend_only() {
        let order = build_order(
            &recommendation(AcquisitionKind::Buy),
            &document(),
            "2026-12-01T00:00:00.000Z",
            today(),
        )
        .unwrap();
        assert_eq!(order.total_minor, 2 * 400_000 + 2 * 5_000);
        assert_eq!(order.requires, vec!["spend.approve"]);
        assert_eq!(order.delivery.len(), 2);
        assert!(order.hosting.is_empty());
        assert_eq!(order.lines[0].price_as_of, "2026-11-10");
        let step = order_step(&order);
        assert_eq!(step.kind, ApprovalStepKind::Payment);
        assert_eq!(step.amount_minor, Some(order.total_minor));
        assert!(step.details.iter().any(|d| d.value.contains("Server X")));
        assert!(step.details.iter().any(|d| d.label == "delivery: Address"));
    }

    #[test]
    fn a_lease_or_colocation_or_contract_also_needs_legal_approval() {
        for kind in [AcquisitionKind::Lease, AcquisitionKind::Colocate] {
            let order = build_order(
                &recommendation(kind),
                &document(),
                "2026-12-01T00:00:00.000Z",
                today(),
            )
            .unwrap();
            assert_eq!(
                order.requires,
                vec!["spend.approve", "legal.approve"],
                "{kind:?}"
            );
        }
        let mut buy = recommendation(AcquisitionKind::Buy);
        buy.contract = true;
        let order = build_order(&buy, &document(), "2026-12-01T00:00:00.000Z", today()).unwrap();
        assert_eq!(order.requires, vec!["spend.approve", "legal.approve"]);
    }

    #[test]
    fn an_order_is_refused_when_it_cannot_be_trusted() {
        let doc = document();
        let build = |rec: &AcquisitionRecommendation| {
            build_order(rec, &doc, "2026-12-01T00:00:00.000Z", today())
        };
        let mut r = recommendation(AcquisitionKind::Buy);
        r.lines[0].quantity = 0;
        assert!(build(&r).unwrap_err().contains("quantity"));
        let mut r = recommendation(AcquisitionKind::Buy);
        r.lines[0].price_as_of = "2026-12-01".into();
        assert!(build(&r).unwrap_err().contains("future"));
        let mut r = recommendation(AcquisitionKind::Buy);
        r.lines[0].price_as_of = "yesterday".into();
        assert!(build(&r).unwrap_err().contains("YYYY-MM-DD"));
        let mut r = recommendation(AcquisitionKind::Buy);
        r.lines[0].unit_price_minor = u64::MAX;
        assert!(build(&r).unwrap_err().contains("overflow"));
        let mut r = recommendation(AcquisitionKind::Buy);
        r.lines[0].expect = None;
        assert!(build(&r).unwrap_err().contains("adds no compute"));
        let mut r = recommendation(AcquisitionKind::Buy);
        r.currency = "eur".into();
        assert!(build(&r).is_err());
        let mut r = recommendation(AcquisitionKind::Buy);
        r.lines.clear();
        assert!(build(&r).is_err());
        let mut r = recommendation(AcquisitionKind::Buy);
        r.lines[0].price_source = "x\ny".into();
        assert!(build(&r).is_err());
        // A purchase needs delivery details; colocation needs hosting details.
        let no_details = AcquisitionDocument::parse("empty.md", "# nothing\n").unwrap();
        let err = build_order(
            &recommendation(AcquisitionKind::Buy),
            &no_details,
            "x",
            today(),
        )
        .unwrap_err();
        assert!(err.contains("delivery details"), "{err}");
        let only_delivery =
            AcquisitionDocument::parse("d.md", "## Delivery details\n- A: b\n").unwrap();
        assert!(
            build_order(
                &recommendation(AcquisitionKind::Colocate),
                &only_delivery,
                "x",
                today()
            )
            .is_err()
        );
    }

    #[test]
    fn an_executor_matches_only_when_it_reports_what_the_line_expects() {
        let expect = ExecutorExpectation {
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            min_cpu_cores: Some(64),
            min_memory_gib: Some(256),
        };
        assert!(expectation_matches(&expect, &facts("a", 64, 256)));
        assert!(expectation_matches(&expect, &facts("a", 128, 512)));
        assert!(
            !expectation_matches(&expect, &facts("a", 32, 256)),
            "too few cores"
        );
        assert!(
            !expectation_matches(&expect, &facts("a", 64, 128)),
            "too little memory"
        );
        let mut other_os = facts("a", 64, 256);
        other_os.os = Some("windows".into());
        assert!(!expectation_matches(&expect, &other_os));
        let mut unknown = facts("a", 64, 256);
        unknown.cpu_cores = None;
        assert!(
            !expectation_matches(&expect, &unknown),
            "an unreported field never matches"
        );
        assert!(!expectation_matches(
            &ExecutorExpectation::default(),
            &facts("a", 64, 256)
        ));
    }

    #[test]
    fn facts_come_from_the_hello_labels_and_resources() {
        let labels: HashMap<_, _> = [
            ("os".to_string(), "Linux".to_string()),
            ("arch".to_string(), "x86_64".to_string()),
        ]
        .into();
        let resources: HashMap<_, _> = [
            ("cpu".to_string(), "64".to_string()),
            ("memory_mb".to_string(), "262144".to_string()),
        ]
        .into();
        let facts = ExecutorFacts::from_hello("exec-1", &labels, &resources, &[], None);
        assert_eq!(facts.os.as_deref(), Some("linux"));
        assert_eq!(facts.cpu_cores, Some(64));
        assert_eq!(facts.memory_mib, Some(262_144));
        let bare = ExecutorFacts::from_hello("exec-2", &HashMap::new(), &HashMap::new(), &[], None);
        assert_eq!(
            (bare.os, bare.cpu_cores, bare.memory_mib),
            (None, None, None)
        );
        // Without an `arch` label the os probe's feature supplies the architecture.
        let os_feature = FeatureDescriptor {
            name: ah_domain_types::executor_features::canonical::OS_LINUX.clone(),
            version: "1.0.0".into(),
            attributes: [
                ("family".to_string(), serde_json::json!("linux")),
                ("arch".to_string(), serde_json::json!("aarch64")),
            ]
            .into(),
            scope: ah_domain_types::executor_features::FeatureScope::SystemWide,
            health: ah_domain_types::executor_features::FeatureHealth::Available,
        };
        let probed = ExecutorFacts::from_hello(
            "exec-3",
            &HashMap::new(),
            &HashMap::new(),
            &[os_feature],
            None,
        );
        assert_eq!(
            (probed.os.as_deref(), probed.arch.as_deref()),
            (Some("linux"), Some("aarch64"))
        );
        assert_eq!(
            (probed.cpu_cores, probed.memory_mib),
            (None, None),
            "a feature without the size attributes reports no size"
        );
    }

    /// The `os` feature as the `os` probe of `ah-executor-features` reports
    /// it for a Linux x86_64 machine of `cores` logical cores and `memory_mib`
    /// of total memory (JSON numbers).
    fn os_feature(cores: u64, memory_mib: u64) -> FeatureDescriptor {
        FeatureDescriptor {
            name: ah_domain_types::executor_features::canonical::OS_LINUX.clone(),
            version: "1.0.0".into(),
            attributes: [
                ("family".to_string(), serde_json::json!("linux")),
                ("arch".to_string(), serde_json::json!("x86_64")),
                ("cpu_cores".to_string(), serde_json::json!(cores)),
                ("memory_mib".to_string(), serde_json::json!(memory_mib)),
            ]
            .into(),
            scope: ah_domain_types::executor_features::FeatureScope::SystemWide,
            health: ah_domain_types::executor_features::FeatureHealth::Available,
        }
    }

    /// A real machine reports its usable memory, a little below what it is
    /// sold with: a 256 GiB Linux server's `MemTotal` is about 251.6 GiB, a
    /// 16 GiB laptop with integrated graphics reports about 15.3 GiB. Such an
    /// executor, reporting through its `os` feature as the probe does,
    /// matches a line for its size and refuses one for the next size up;
    /// a machine of the next size down does not match.
    #[test]
    fn a_real_shaped_executor_matches_a_cpu_and_memory_line() {
        let line = |cores: u32, gib: u32| ExecutorExpectation {
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            min_cpu_cores: Some(cores),
            min_memory_gib: Some(gib),
        };
        let reported = |cores: u64, memory_mib: u64| {
            ExecutorFacts::from_hello(
                "exec-real",
                &HashMap::new(),
                &HashMap::new(),
                &[os_feature(cores, memory_mib)],
                Some(Utc::now()),
            )
        };
        let server = reported(64, 257_672);
        assert_eq!(
            (server.cpu_cores, server.memory_mib),
            (Some(64), Some(257_672))
        );
        assert!(expectation_matches(&line(64, 256), &server));
        assert!(!expectation_matches(&line(64, 512), &server), "more memory");
        assert!(!expectation_matches(&line(96, 256), &server), "more cores");
        let laptop = reported(8, 15_663);
        assert!(expectation_matches(&line(8, 16), &laptop));
        assert!(!expectation_matches(&line(8, 32), &laptop));
        let smaller = reported(64, 240 * 1024);
        assert!(
            !expectation_matches(&line(64, 256), &smaller),
            "a 240 GiB machine is not a 256 GiB one"
        );
        // A resource the executor reports instead takes precedence, and a
        // zero is not a size.
        let resources: HashMap<_, _> = [("cpu".to_string(), "128".to_string())].into();
        let both = ExecutorFacts::from_hello(
            "exec-both",
            &HashMap::new(),
            &resources,
            &[os_feature(0, 0)],
            None,
        );
        assert_eq!((both.cpu_cores, both.memory_mib), (Some(128), None));
    }

    #[test]
    fn an_order_is_verified_when_every_machine_line_has_all_its_executors() {
        let mut order = build_order(
            &recommendation(AcquisitionKind::Buy),
            &document(),
            "x",
            today(),
        )
        .unwrap();
        assert!(
            !apply_enrollment(&mut order, &facts("small", 8, 16), "t0"),
            "a machine that does not match"
        );
        assert!(apply_enrollment(&mut order, &facts("a", 64, 256), "t1"));
        assert!(!order.verification.is_verified(), "one of two machines");
        assert!(
            !apply_enrollment(&mut order, &facts("a", 64, 256), "t2"),
            "the same executor twice"
        );
        assert!(apply_enrollment(&mut order, &facts("b", 64, 256), "t3"));
        assert_eq!(order.verification.verified_at.as_deref(), Some("t3"));
        assert!(
            !apply_enrollment(&mut order, &facts("c", 64, 256), "t4"),
            "a verified order takes no more"
        );
        assert_eq!(order.verification.matches.len(), 2);
    }

    #[test]
    fn only_a_spend_only_order_completes_on_its_confirmation_page() {
        let mut buy = recommendation(AcquisitionKind::Buy);
        assert_eq!(
            order_surface(&buy).unwrap(),
            None,
            "no checkout page, no surface"
        );
        buy.checkout_url = Some("https://shop.vendor-one.example.test/checkout".into());
        assert_eq!(
            order_surface(&buy).unwrap().map(|s| s.completion),
            Some(ApprovalCompletion::PersonConfirms)
        );
        buy.confirmation_url = Some("https://shop.vendor-one.example.test/thanks".into());
        assert_eq!(
            order_surface(&buy).unwrap().map(|s| s.completion),
            Some(ApprovalCompletion::PageUrlStartsWith {
                url: "https://shop.vendor-one.example.test/thanks".into()
            })
        );
        let mut contract = buy.clone();
        contract.contract = true;
        assert!(order_surface(&contract).unwrap_err().contains("legal.approve"));
        for kind in [AcquisitionKind::Lease, AcquisitionKind::Colocate] {
            let mut other = buy.clone();
            other.kind = kind;
            assert!(order_surface(&other).is_err(), "{kind:?}");
        }
        let mut no_checkout = buy.clone();
        no_checkout.checkout_url = None;
        assert!(order_surface(&no_checkout).unwrap_err().contains("checkoutUrl"));
    }

    #[test]
    fn only_a_machine_enrolled_since_the_approval_takes_a_place() {
        let approved = Utc::now();
        let mut machine = facts("a", 64, 256);
        machine.enrolled_at = Some(approved);
        assert!(enrolled_since(&machine, approved), "the same second");
        machine.enrolled_at = Some(approved + chrono::Duration::hours(1));
        assert!(enrolled_since(&machine, approved));
        machine.enrolled_at = Some(approved - chrono::Duration::seconds(2));
        assert!(
            !enrolled_since(&machine, approved),
            "enrolled before the approval"
        );
        machine.enrolled_at = None;
        assert!(!enrolled_since(&machine, approved), "unknown enrollment");
    }
}
