// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire types of the workspace index: the daemon's in-memory index of a
//! hosted checkout's issue files and AREQ cards
//! (`specs/Agentic-Issue-Tracking.md` § The Daemon's In-Memory Index;
//! `specs/REST-Service/API.md` § Workspaces). Shared by the REST server and the
//! WebUI's typed client (`js-libs/rest-client`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// An issue's status: the first token of its `:status:` when it is in the
/// Issue-Files vocabulary, else `nonconforming` (a closure word such as
/// `fixed`, prose, or no `:status:` at all).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceIssueStatus {
    Filed,
    Provisional,
    Open,
    InProgress,
    Nonconforming,
}

impl WorkspaceIssueStatus {
    pub const ALL: [WorkspaceIssueStatus; 5] = [
        WorkspaceIssueStatus::Filed,
        WorkspaceIssueStatus::Provisional,
        WorkspaceIssueStatus::Open,
        WorkspaceIssueStatus::InProgress,
        WorkspaceIssueStatus::Nonconforming,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            WorkspaceIssueStatus::Filed => "filed",
            WorkspaceIssueStatus::Provisional => "provisional",
            WorkspaceIssueStatus::Open => "open",
            WorkspaceIssueStatus::InProgress => "in_progress",
            WorkspaceIssueStatus::Nonconforming => "nonconforming",
        }
    }

    /// The four values of the vocabulary: an issue that is live.
    pub fn is_live(self) -> bool {
        self != WorkspaceIssueStatus::Nonconforming
    }

    /// The status a `:status:` property value reads as: its first token,
    /// lowercased, trailing `:;,.` removed, `in-progress` read as `in_progress`.
    pub fn from_property(value: Option<&str>) -> Self {
        let token = value
            .and_then(|v| v.split_whitespace().next())
            .unwrap_or("")
            .to_ascii_lowercase();
        match token.trim_end_matches([':', ';', ',', '.']) {
            "filed" => WorkspaceIssueStatus::Filed,
            "provisional" => WorkspaceIssueStatus::Provisional,
            "open" => WorkspaceIssueStatus::Open,
            "in_progress" | "in-progress" => WorkspaceIssueStatus::InProgress,
            _ => WorkspaceIssueStatus::Nonconforming,
        }
    }
}

/// An AREQ card's status as one checkout computes it: the AREQ ledger's stage
/// names (`specs/Manager-Agent.md` FM-AREQ42) up to `implemented`, and the
/// terminal ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceAreqStatus {
    Proposed,
    Approved,
    Planned,
    Implemented,
    Rejected,
    Superseded,
    Withdrawn,
}

impl WorkspaceAreqStatus {
    pub const ALL: [WorkspaceAreqStatus; 7] = [
        WorkspaceAreqStatus::Proposed,
        WorkspaceAreqStatus::Approved,
        WorkspaceAreqStatus::Planned,
        WorkspaceAreqStatus::Implemented,
        WorkspaceAreqStatus::Rejected,
        WorkspaceAreqStatus::Superseded,
        WorkspaceAreqStatus::Withdrawn,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            WorkspaceAreqStatus::Proposed => "proposed",
            WorkspaceAreqStatus::Approved => "approved",
            WorkspaceAreqStatus::Planned => "planned",
            WorkspaceAreqStatus::Implemented => "implemented",
            WorkspaceAreqStatus::Rejected => "rejected",
            WorkspaceAreqStatus::Superseded => "superseded",
            WorkspaceAreqStatus::Withdrawn => "withdrawn",
        }
    }

    /// Proposed, approved or planned: not implemented, not taken off the path.
    pub fn is_outstanding(self) -> bool {
        matches!(
            self,
            WorkspaceAreqStatus::Proposed
                | WorkspaceAreqStatus::Approved
                | WorkspaceAreqStatus::Planned
        )
    }
}

/// `GET /api/v1/workspaces/{id}/index`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIndexSummary {
    pub workspace_id: String,
    /// Changes whenever any indexed file changed.
    pub revision: String,
    pub computed_at: DateTime<Utc>,
    pub issues: WorkspaceIssueCounts,
    pub areqs: WorkspaceAreqCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIssueCounts {
    /// filed + provisional + open + in_progress.
    pub live: u64,
    /// Every `issues/*.org` file.
    pub total: u64,
    pub by_status: BTreeMap<String, u64>,
    /// `issues/*.md` files from before the org migration; not listed.
    pub legacy_markdown: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAreqCounts {
    /// proposed + approved + planned.
    pub outstanding: u64,
    pub total: u64,
    pub by_status: BTreeMap<String, u64>,
    /// Headings naming an AREQ at a level other than `###` (not cards).
    pub uncarded: u64,
}

/// One `issues/*.org` file: the drawer properties of
/// `ah-lib/specs/Issue-Files.md` § Required properties, and its title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIssue {
    /// The file stem, used in URLs.
    pub name: String,
    /// `issues/<name>.org`.
    pub path: String,
    /// `#+TITLE:`, or the name when absent.
    pub title: String,
    pub status: WorkspaceIssueStatus,
    /// `:status:` as written; `None` when absent.
    pub status_text: Option<String>,
    /// `:recorded:`.
    pub recorded: Option<String>,
    /// `:observed_in:`.
    pub observed_in: Option<String>,
    /// `:area:`.
    pub area: Option<String>,
}

/// `GET /api/v1/workspaces/{id}/issues`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIssueList {
    pub revision: String,
    pub computed_at: DateTime<Utc>,
    pub items: Vec<WorkspaceIssue>,
    /// More files than the index holds (5,000).
    pub truncated: bool,
}

/// `GET /api/v1/workspaces/{id}/issues/{name}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIssueDetail {
    #[serde(flatten)]
    pub issue: WorkspaceIssue,
    /// The file's org source; the client renders it.
    pub text: String,
    pub truncated: bool,
}

/// A milestone that cites an AREQ in its introduction, `*** Spec Changes` or
/// `*** Requirements` (`ah_areq_ledger::milestones`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAreqMilestone {
    pub file: String,
    pub id: String,
    pub title: String,
    /// The milestone's `:status:` as written.
    pub status: String,
}

/// One AREQ card: what its heading and body carry, and the milestones that
/// cite it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAreq {
    pub id: String,
    /// The heading text after the id, without the status tag.
    pub title: String,
    pub spec_path: String,
    /// 1-based line of the card's heading.
    pub line: u64,
    pub status: WorkspaceAreqStatus,
    /// The heading's `[status:…]` tag as written, or `None`.
    pub status_tag: Option<String>,
    pub outstanding: bool,
    /// The card body (Markdown, without its heading); cards are short.
    pub text: String,
    pub milestones: Vec<WorkspaceAreqMilestone>,
}

/// `GET /api/v1/workspaces/{id}/areqs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAreqList {
    pub revision: String,
    pub computed_at: DateTime<Utc>,
    pub items: Vec<WorkspaceAreq>,
    pub truncated: bool,
}

/// The spec section a card sits in: the nearest heading above it at a level
/// above `###`, to the next heading at that level or above.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAreqSection {
    pub heading: String,
    pub start_line: u64,
    pub text: String,
    pub truncated: bool,
}

/// `GET /api/v1/workspaces/{id}/areqs/{areqId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAreqDetail {
    #[serde(flatten)]
    pub areq: WorkspaceAreq,
    pub section: WorkspaceAreqSection,
}
