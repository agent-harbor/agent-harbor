// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah team` — commercial-platform TEAM administration (Org-Team **OT7**).
//!
//! A thin REST client for the platform team-management endpoints under
//! `/api/v1/orgs/:org_id/teams…` (see
//! `platform/crates/ah-platform-api/src/team_management_handlers.rs`). Every
//! endpoint is org-admin-gated server-side and authenticates the caller's
//! bearer/API-key token — exactly the CLI auth already resolved by
//! [`RestTargetArgs`]. The platform base URL is resolved the same way every
//! other REST-backed `ah` command resolves it (`--remote-server` / config
//! `[network] service-base-url` / `AH_REMOTE_SERVER` — see [`crate::rest_cli`]),
//! which is the same `service-base-url` the paid-Extras entitlement client
//! (`agent::extensions_entitlement`) targets.
//!
//! The acting org is resolved from `--org`, falling back to the
//! `AH_PLATFORM_ORG` environment variable (the same env var
//! `agent::extensions_entitlement::platform_org_from_env` reads for the launch-gate
//! entitlement check).

use ah_rest_client::{
    AddTeamMemberRequest, ChangeTeamMemberRoleRequest, CreateTeamRequest, MoveWorkspaceRequest,
    RenameTeamRequest, TeamInvitationRequest,
};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};

use crate::agent::extensions_entitlement::platform_org_from_env;
use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout_line};

/// `ah team` command group.
#[derive(Debug, Clone, Args)]
pub struct TeamArgs {
    #[command(subcommand)]
    pub command: TeamCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum TeamCommands {
    /// List the org's active teams.
    List(TeamListArgs),
    /// Create a team.
    Create(TeamCreateArgs),
    /// Rename a team.
    Rename(TeamRenameArgs),
    /// Soft-delete a team (its resources fall back to org level).
    Delete(TeamDeleteArgs),
    /// Team membership commands.
    Member(TeamMemberArgs),
    /// Workspace ownership commands.
    Workspace(TeamWorkspaceArgs),
    /// Team executor-enrollment commands.
    Executor(TeamExecutorArgs),
}

/// Flags shared by every team subcommand: the REST target/auth and the acting
/// org id.
#[derive(Debug, Clone, Args)]
pub struct TeamCommonArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Acting org id. Falls back to the `AH_PLATFORM_ORG` environment variable.
    #[arg(long = "org")]
    pub org: Option<String>,
}

impl TeamCommonArgs {
    /// Resolve the acting org id (`--org` > `AH_PLATFORM_ORG`).
    fn resolve_org(&self) -> Result<String> {
        match self.org.clone().or_else(platform_org_from_env) {
            Some(org) if !org.trim().is_empty() => Ok(org),
            _ => bail!(
                "no org specified; pass --org <id> or set the AH_PLATFORM_ORG environment variable"
            ),
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct TeamListArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
}

#[derive(Debug, Clone, Args)]
pub struct TeamCreateArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Human-readable team name.
    #[arg(long = "name")]
    pub name: String,
    /// URL-safe slug (defaults to a slugified name server-side).
    #[arg(long = "slug")]
    pub slug: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct TeamRenameArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id to rename.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
    /// New team name.
    #[arg(long = "name")]
    pub name: String,
}

#[derive(Debug, Clone, Args)]
pub struct TeamDeleteArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id to delete.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct TeamMemberArgs {
    #[command(subcommand)]
    pub command: TeamMemberCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum TeamMemberCommands {
    /// List a team's members.
    List(TeamMemberListArgs),
    /// Add an existing org member to the team.
    Add(TeamMemberAddArgs),
    /// Invite a NEW person (by email) onto the org + team.
    Invite(TeamMemberInviteArgs),
    /// Change a team member's role.
    Role(TeamMemberRoleArgs),
    /// Remove a member from the team.
    Remove(TeamMemberRemoveArgs),
}

#[derive(Debug, Clone, Args)]
pub struct TeamMemberListArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct TeamMemberAddArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
    /// User id of the existing org member to add.
    #[arg(long = "user")]
    pub user: String,
    /// Team role: `team_admin | member | viewer` (defaults to `member`).
    #[arg(long = "role")]
    pub role: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct TeamMemberInviteArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id the invitee should join on accept.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
    /// Email address to invite.
    #[arg(long = "email")]
    pub email: String,
    /// Team role granted on accept: `team_admin | member | viewer` (defaults to
    /// `member` server-side).
    #[arg(long = "role")]
    pub role: Option<String>,
    /// Org role granted on accept: `owner | billing_admin | operator | viewer`.
    #[arg(long = "org-role", default_value = "operator")]
    pub org_role: String,
}

#[derive(Debug, Clone, Args)]
pub struct TeamMemberRoleArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
    /// User id whose role changes.
    #[arg(long = "user")]
    pub user: String,
    /// New team role: `team_admin | member | viewer`.
    #[arg(long = "role")]
    pub role: String,
}

#[derive(Debug, Clone, Args)]
pub struct TeamMemberRemoveArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
    /// User id to remove.
    #[arg(long = "user")]
    pub user: String,
}

#[derive(Debug, Clone, Args)]
pub struct TeamWorkspaceArgs {
    #[command(subcommand)]
    pub command: TeamWorkspaceCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum TeamWorkspaceCommands {
    /// Move a workspace between teams (or back to org level).
    Move(TeamWorkspaceMoveArgs),
}

#[derive(Debug, Clone, Args)]
pub struct TeamWorkspaceMoveArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Workspace id to move.
    pub workspace: String,
    /// Destination team id.
    #[arg(long = "to-team", conflicts_with = "to_org_level")]
    pub to_team: Option<String>,
    /// Move the workspace back to org level (no team).
    #[arg(long = "to-org-level", conflicts_with = "to_team")]
    pub to_org_level: bool,
}

#[derive(Debug, Clone, Args)]
pub struct TeamExecutorArgs {
    #[command(subcommand)]
    pub command: TeamExecutorCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum TeamExecutorCommands {
    /// Enroll (authorize) an executor to serve the team.
    Enroll(TeamExecutorEnrollArgs),
    /// Revoke an executor's team enrollment.
    Revoke(TeamExecutorRevokeArgs),
}

#[derive(Debug, Clone, Args)]
pub struct TeamExecutorEnrollArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
    /// Executor id to enroll.
    #[arg(long = "executor")]
    pub executor: String,
}

#[derive(Debug, Clone, Args)]
pub struct TeamExecutorRevokeArgs {
    #[command(flatten)]
    pub common: TeamCommonArgs,
    /// Team id.
    #[arg(value_name = "TEAM")]
    pub team_id: String,
    /// Executor id to revoke.
    #[arg(long = "executor")]
    pub executor: String,
}

impl TeamArgs {
    pub async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            TeamCommands::List(args) => args.run(config, json).await,
            TeamCommands::Create(args) => args.run(config, json).await,
            TeamCommands::Rename(args) => args.run(config, json).await,
            TeamCommands::Delete(args) => args.run(config, json).await,
            TeamCommands::Member(args) => args.run(config, json).await,
            TeamCommands::Workspace(args) => args.run(config, json).await,
            TeamCommands::Executor(args) => args.run(config, json).await,
        }
    }
}

impl TeamListArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        let teams = target.rest_client().list_teams(&org).await?;
        if json {
            print_json(&teams)
        } else {
            for team in teams {
                write_stdout_line(format!(
                    "{}\t{}\t{}\t{}\t{} members",
                    team.id, team.name, team.slug, team.status, team.member_count
                ))?;
            }
            Ok(())
        }
    }
}

impl TeamCreateArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        let team = target
            .rest_client()
            .create_team(
                &org,
                &CreateTeamRequest {
                    name: self.name,
                    slug: self.slug,
                },
            )
            .await?;
        if json {
            print_json(&team)
        } else {
            write_stdout_line(format!("{}\t{}\t{}", team.id, team.name, team.slug))
        }
    }
}

impl TeamRenameArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        let team = target
            .rest_client()
            .rename_team(&org, &self.team_id, &RenameTeamRequest { name: self.name })
            .await?;
        if json {
            print_json(&team)
        } else {
            write_stdout_line(format!("{}\t{}", team.id, team.name))
        }
    }
}

impl TeamDeleteArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        target.rest_client().delete_team(&org, &self.team_id).await?;
        if json {
            print_json(&serde_json::json!({ "deleted": self.team_id }))
        } else {
            write_stdout_line(format!("deleted {}", self.team_id))
        }
    }
}

impl TeamMemberArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            TeamMemberCommands::List(args) => args.run(config, json).await,
            TeamMemberCommands::Add(args) => args.run(config, json).await,
            TeamMemberCommands::Invite(args) => args.run(config, json).await,
            TeamMemberCommands::Role(args) => args.run(config, json).await,
            TeamMemberCommands::Remove(args) => args.run(config, json).await,
        }
    }
}

impl TeamMemberListArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        let members = target.rest_client().list_team_members(&org, &self.team_id).await?;
        if json {
            print_json(&members)
        } else {
            for member in members {
                write_stdout_line(format!(
                    "{}\t{}\t{}\t{}",
                    member.user_id,
                    member.email,
                    member.name.as_deref().unwrap_or(""),
                    member.role
                ))?;
            }
            Ok(())
        }
    }
}

impl TeamMemberAddArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        let member = target
            .rest_client()
            .add_team_member(
                &org,
                &self.team_id,
                &AddTeamMemberRequest {
                    user_id: self.user,
                    role: self.role,
                },
            )
            .await?;
        if json {
            print_json(&member)
        } else {
            write_stdout_line(format!("{}\t{}", member.user_id, member.role))
        }
    }
}

impl TeamMemberInviteArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        let invitation = target
            .rest_client()
            .invite_to_team(
                &org,
                &TeamInvitationRequest {
                    email: self.email,
                    role: self.org_role,
                    team_id: Some(self.team_id),
                    team_role: self.role,
                },
            )
            .await?;
        if json {
            print_json(&serde_json::json!({
                "id": invitation.id,
                "email": invitation.email,
                "role": invitation.role,
                "token": invitation.token,
                "expiresAt": invitation.expires_at,
                "createdAt": invitation.created_at,
            }))
        } else {
            write_stdout_line(format!("invited {}\t{}", invitation.email, invitation.id))
        }
    }
}

impl TeamMemberRoleArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        let member = target
            .rest_client()
            .change_team_member_role(
                &org,
                &self.team_id,
                &self.user,
                &ChangeTeamMemberRoleRequest { role: self.role },
            )
            .await?;
        if json {
            print_json(&member)
        } else {
            write_stdout_line(format!("{}\t{}", member.user_id, member.role))
        }
    }
}

impl TeamMemberRemoveArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        target.rest_client().remove_team_member(&org, &self.team_id, &self.user).await?;
        if json {
            print_json(&serde_json::json!({ "removed": self.user }))
        } else {
            write_stdout_line(format!("removed {}", self.user))
        }
    }
}

impl TeamWorkspaceArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            TeamWorkspaceCommands::Move(args) => args.run(config, json).await,
        }
    }
}

impl TeamWorkspaceMoveArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        if self.to_team.is_none() && !self.to_org_level {
            bail!("specify a destination: --to-team <team> or --to-org-level");
        }
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        // `--to-org-level` clears the team (`None`); `--to-team` sets it.
        let team_id = self.to_team.clone();
        target
            .rest_client()
            .move_workspace_team(&org, &self.workspace, &MoveWorkspaceRequest { team_id })
            .await?;
        let destination = self.to_team.as_deref().unwrap_or("org-level");
        if json {
            print_json(&serde_json::json!({
                "workspace": self.workspace,
                "teamId": self.to_team,
            }))
        } else {
            write_stdout_line(format!("moved {} to {}", self.workspace, destination))
        }
    }
}

impl TeamExecutorArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            TeamExecutorCommands::Enroll(args) => args.run(config, json).await,
            TeamExecutorCommands::Revoke(args) => args.run(config, json).await,
        }
    }
}

impl TeamExecutorEnrollArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        target
            .rest_client()
            .enroll_team_executor(&org, &self.team_id, &self.executor)
            .await?;
        if json {
            print_json(&serde_json::json!({
                "enrolled": self.executor,
                "team": self.team_id,
            }))
        } else {
            write_stdout_line(format!("enrolled {} for {}", self.executor, self.team_id))
        }
    }
}

impl TeamExecutorRevokeArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let org = self.common.resolve_org()?;
        let target = self.common.rest.client(config)?;
        target
            .rest_client()
            .revoke_team_executor(&org, &self.team_id, &self.executor)
            .await?;
        if json {
            print_json(&serde_json::json!({
                "revoked": self.executor,
                "team": self.team_id,
            }))
        } else {
            write_stdout_line(format!("revoked {} for {}", self.executor, self.team_id))
        }
    }
}
