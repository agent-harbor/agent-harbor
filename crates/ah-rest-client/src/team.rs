// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request/response types for the commercial-platform TEAM management API
//! (Org-Team **OT7**), served by `platform/crates/ah-platform-api` under
//! `/api/v1/orgs/:org_id/teams…` (admin-gated; authenticates both browser
//! cookie sessions and bearer/CLI tokens).
//!
//! These mirror the platform handler's wire shapes
//! (`team_management_handlers.rs`) and the TS reference client
//! (`js-libs/rest-client`): every body/response is `camelCase` on the wire.
//! The typed [`crate::RestClient`] methods that use them live in
//! [`crate::client`].

use serde::{Deserialize, Serialize};

/// A first-class team within an org (with its live active-member count).
/// Response of the team list / create / rename endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Team {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub status: String,
    pub member_count: i64,
}

/// A member of a first-class team (with its team role).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMember {
    pub user_id: String,
    pub email: String,
    #[serde(default)]
    pub name: Option<String>,
    /// `team_admin | member | viewer`.
    pub role: String,
}

/// Body of `POST /teams` — create a team. `slug` defaults to a slugified
/// `name` server-side when omitted.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTeamRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

/// Body of `PATCH /teams/:team_id` — rename a team.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameTeamRequest {
    pub name: String,
}

/// Body of `POST /teams/:team_id/members` — add (or reactivate) a member.
/// `role` defaults to `member` server-side.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTeamMemberRequest {
    pub user_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Body of `PATCH /teams/:team_id/members/:user_id` — change a member's role.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeTeamMemberRoleRequest {
    pub role: String,
}

/// Body of `PATCH /workspaces/:workspace_id/team` — move a workspace between
/// teams. A `null`/absent `teamId` moves it back to the org level (no team).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveWorkspaceRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
}

/// Body of `POST /team/invitations` — invite a NEW person by email. When
/// `team_id` is set the invitee becomes BOTH an org member (with org `role`)
/// AND a member of `team_id` (with `team_role`, defaulting to `member`) on
/// accept. Mirrors the TS client's `inviteToTeam` (which fills the team fields
/// on the shared org-invitation endpoint).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamInvitationRequest {
    pub email: String,
    /// The org role granted on accept (`owner | billing_admin | operator |
    /// viewer`).
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    /// The team role granted when `team_id` is set (`team_admin | member |
    /// viewer`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_role: Option<String>,
}

/// Response of `POST /team/invitations` — the created invitation. `token` (the
/// raw single-use accept token) is present ONLY on the create response.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamInvitation {
    pub id: String,
    pub email: String,
    pub role: String,
    #[serde(default)]
    pub token: Option<String>,
    pub expires_at: String,
    pub created_at: String,
}
