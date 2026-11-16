// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prepared compute orders (`specs/Fleet-Balance/Compute-Remedies.md` § 7,
//! FBAL-AREQ9; milestone AQ8 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! An acquisition review's recommendation to buy, colocate or lease a machine
//! becomes a [`PreparedOrder`]: the vendor, the lines, each price with its
//! source and date, the delivery or hosting details from the workspace's
//! compute acquisition document, and an expiry. It is raised as an approval
//! request (`crate::approvals`) of the `spend.approve` category (and
//! `legal.approve` too for a contract or a lease), and is *verified* when an
//! executor matching one of its lines enrolls.
//!
//! Wire spellings are camelCase, as in `crate::approvals`.

use serde::{Deserialize, Serialize};

use crate::approvals::{ApprovalDetail, ApprovalRequest};

/// What the review recommends doing with the money.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionKind {
    /// Buy a machine outright; it is delivered to the operator.
    Buy,
    /// Buy a machine and host it at a colocation facility.
    Colocate,
    /// Lease a machine (a contract that runs for a term).
    Lease,
}

impl AcquisitionKind {
    /// Whether the order commits the operator to a contract or a lease, which
    /// needs `legal.approve` besides `spend.approve` (FBAL-AREQ9).
    pub fn is_contract(self) -> bool {
        !matches!(self, AcquisitionKind::Buy)
    }
}

/// The seller or host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Vendor {
    /// The vendor's name, as the order and the payee's grant name it.
    pub name: String,
    /// The vendor's site: the host (or URL) the payment is made on.
    pub site: String,
}

/// What an executor must report for an enrolling machine to count as this
/// line's. Every field that is set must hold; an executor that does not report
/// a field the line sets does not match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExecutorExpectation {
    /// Operating system family, lowercase (`linux`, `macos`, `windows`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// CPU architecture (`x86_64`, `aarch64`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    /// The least number of logical CPU cores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cpu_cores: Option<u32>,
    /// The least memory, in GiB, as a machine is sold with it. An operating
    /// system reports a few percent less (what firmware and the kernel
    /// reserve), so an enrolling executor matches when it reports at least
    /// 94% of it (`ah_rest_server::compute_orders::MEMORY_RESERVE_ALLOWANCE_PERCENT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_memory_gib: Option<u32>,
}

impl ExecutorExpectation {
    /// Whether the expectation sets anything to check.
    pub fn is_empty(&self) -> bool {
        self.os.is_none()
            && self.arch.is_none()
            && self.min_cpu_cores.is_none()
            && self.min_memory_gib.is_none()
    }
}

/// One line of the review's recommendation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RecommendedLine {
    /// What is ordered, in the vendor's words.
    pub description: String,
    /// How many.
    pub quantity: u32,
    /// The price of one, in minor units of the recommendation's currency.
    pub unit_price_minor: u64,
    /// Where the price came from (a listing, a quote, a price book).
    pub price_source: String,
    /// The date the price was read (`YYYY-MM-DD`).
    pub price_as_of: String,
    /// The machine this line adds, when it adds one: what an enrolling
    /// executor must match. A line without it (rack rails, a warranty) adds no
    /// executor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<ExecutorExpectation>,
}

/// What an acquisition review recommends (the part of its written output that
/// is a purchase).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AcquisitionRecommendation {
    /// The review that made it.
    pub review_id: String,
    /// Buy, colocate or lease.
    pub kind: AcquisitionKind,
    /// From whom.
    pub vendor: Vendor,
    /// The currency of every price (ISO 4217).
    pub currency: String,
    /// What is ordered.
    pub lines: Vec<RecommendedLine>,
    /// Whether the order is made under a contract even when it is a purchase
    /// (a framework agreement, terms the vendor asks to be signed).
    #[serde(default)]
    pub contract: bool,
    /// The page the payment is made on, when the agent prepared one (the
    /// surface the person completes the order on, APR-AREQ3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_url: Option<String>,
    /// The vault payment method a session holding the payment capability pays
    /// with (APR-AREQ5): its id only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_method: Option<String>,
    /// The vendor's order confirmation page, when Agent Harbor can verify the
    /// order by the prepared surface reaching it (Compute-Remedies.md § 7,
    /// AQ4's `page_url_starts_with`). Needs `checkout_url`. Only an order that
    /// needs `spend.approve` alone may name one: reaching a page is no
    /// person's `legal.approve`, so a contract or a lease is completed by a
    /// person's confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_url: Option<String>,
}

/// One line of a prepared order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OrderLine {
    /// What is ordered.
    pub description: String,
    /// How many.
    pub quantity: u32,
    /// The price of one, in minor units.
    pub unit_price_minor: u64,
    /// `quantity` times `unit_price_minor`.
    pub line_total_minor: u64,
    /// Where the price came from.
    pub price_source: String,
    /// The date the price was read (`YYYY-MM-DD`).
    pub price_as_of: String,
    /// The machine the line adds, when it adds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<ExecutorExpectation>,
}

/// An executor that enrolled and was matched to a line of an order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EnrollmentMatch {
    /// The executor that enrolled.
    pub executor_id: String,
    /// The index of the order line it matched.
    pub line: usize,
    /// When the match was recorded (ISO 8601).
    pub at: String,
}

/// Whether the machines an order bought have enrolled.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OrderVerification {
    /// The executors matched to lines so far.
    #[serde(default)]
    pub matches: Vec<EnrollmentMatch>,
    /// Set when every machine line has all its executors: the order is
    /// verified (ISO 8601).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<String>,
}

impl OrderVerification {
    /// Whether the order is verified.
    pub fn is_verified(&self) -> bool {
        self.verified_at.is_some()
    }
}

/// The prepared order an approval request carries (FBAL-AREQ9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PreparedOrder {
    /// The acquisition review whose recommendation this is.
    pub review_id: String,
    /// Buy, colocate or lease.
    pub kind: AcquisitionKind,
    /// From whom.
    pub vendor: Vendor,
    /// The currency of every price.
    pub currency: String,
    /// The lines.
    pub lines: Vec<OrderLine>,
    /// The sum of the lines, in minor units.
    pub total_minor: u64,
    /// Delivery details from the compute acquisition document (a purchase).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery: Vec<ApprovalDetail>,
    /// Hosting details from the compute acquisition document (colocation or a
    /// lease).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosting: Vec<ApprovalDetail>,
    /// The acquisition document the details came from (its file name).
    pub document: String,
    /// When the order lapses unless approved (ISO 8601).
    pub expires_at: String,
    /// The categories a person needs to complete it (`spend.approve`, and
    /// `legal.approve` for a contract or a lease).
    pub requires: Vec<String>,
    /// Whether the machines it buys have enrolled.
    #[serde(default)]
    pub verification: OrderVerification,
}

/// `POST /api/v1/compute-orders`: raise a prepared order for a recommendation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateComputeOrder {
    /// The recommendation to prepare.
    pub recommendation: AcquisitionRecommendation,
    /// When the order lapses (ISO 8601, in the future).
    pub expires_at: String,
    /// The session parked on the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The task, for a caller whose credential does not name one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// A prepared order with the approval request that carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComputeOrder {
    /// The approval request (`/approval-requests/{id}` decides and withdraws
    /// it).
    pub request: ApprovalRequest,
    /// The order.
    pub order: PreparedOrder,
}
