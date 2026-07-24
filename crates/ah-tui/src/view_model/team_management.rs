// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Team-management view model (Org-Team **OT7**) — the TUI counterpart of the
//! WebUI `<PlatformOnly feature="teams">` team-management surface.
//!
//! This backs the `SettingsTab::Teams` tab: a list of the org's first-class
//! teams (name / slug / member count) with per-team expansion into the member
//! roster (name / email / role) and the core admin actions — create / rename /
//! delete a team, add / remove a member, and cycle a member's role
//! (`team_admin | member | viewer`).
//!
//! The admin surface is a **commercial** feature: the platform team-management
//! endpoints are AdminOrg-gated and only exist on the commercial platform. When
//! they are unavailable (OSS / self-hosted, non-admin caller, or no org context)
//! the tab degrades to a concise notice rather than erroring — mirroring the
//! WebUI's `PlatformOnly` gating.
//!
//! Mirroring the Share popup (`share_modal.rs`), all REST access goes through an
//! injectable async seam ([`TeamApi`], backed by `ah_rest_client::RestClient` in
//! production and a fake in tests), key handling is synchronous and produces a
//! [`TeamIntent`], and the async apply is a small set of free functions
//! ([`perform_team_intent`]). This keeps the tab fully headless-testable without
//! a live server.

use ah_rest_client::team::{
    AddTeamMemberRequest, ChangeTeamMemberRoleRequest, CreateTeamRequest, RenameTeamRequest, Team,
    TeamMember,
};
use async_trait::async_trait;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// The concise gating notice shown when team management is not available for
/// this caller / deployment. Mirrors the WebUI `PlatformOnly` fallback copy.
pub const TEAM_UNAVAILABLE_NOTICE: &str =
    "Team management requires a commercial deployment / org-admin.";

/// Error surfaced by the [`TeamApi`] seam.
///
/// `Unavailable` is the graceful-gating signal: the endpoints are admin-gated /
/// absent (403 / 404 / 501) or there is no org context. It renders as a notice.
/// `Other` is any real failure (network, 5xx, serialization) and surfaces as a
/// transient status line without hiding the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamApiError {
    /// Team management is not available for this deployment / caller.
    Unavailable(String),
    /// A transient / unexpected error performing the request.
    Other(String),
}

/// The async seam the Teams tab drives. Backed by `ah_rest_client::RestClient`
/// in production (see the impl below) and a fake in tests. Each method maps the
/// typed `ah-rest-client` team method 1:1 — no reimplemented HTTP.
#[async_trait]
pub trait TeamApi: Send + Sync {
    /// List the org's active teams (+ live member counts).
    async fn list_teams(&self, org: &str) -> Result<Vec<Team>, TeamApiError>;
    /// Create a team in the org.
    async fn create_team(&self, org: &str, name: &str) -> Result<Team, TeamApiError>;
    /// Rename a team.
    async fn rename_team(&self, org: &str, team: &str, name: &str) -> Result<Team, TeamApiError>;
    /// Soft-delete a team.
    async fn delete_team(&self, org: &str, team: &str) -> Result<(), TeamApiError>;
    /// List a team's members (name / email / role).
    async fn list_team_members(
        &self,
        org: &str,
        team: &str,
    ) -> Result<Vec<TeamMember>, TeamApiError>;
    /// Add (or reactivate) an existing org member to the team.
    async fn add_team_member(
        &self,
        org: &str,
        team: &str,
        user_id: &str,
        role: Option<&str>,
    ) -> Result<TeamMember, TeamApiError>;
    /// Change a member's team role.
    async fn change_team_member_role(
        &self,
        org: &str,
        team: &str,
        user: &str,
        role: &str,
    ) -> Result<TeamMember, TeamApiError>;
    /// Remove a member from the team.
    async fn remove_team_member(
        &self,
        org: &str,
        team: &str,
        user: &str,
    ) -> Result<(), TeamApiError>;
}

/// Map a `RestClientError` to a [`TeamApiError`], routing the admin-gating status
/// codes (403 Forbidden, 404 Not Found, 501 Not Implemented) to `Unavailable` so
/// the tab degrades gracefully instead of erroring.
impl From<ah_rest_client::RestClientError> for TeamApiError {
    fn from(err: ah_rest_client::RestClientError) -> Self {
        use ah_rest_client::RestClientError;
        match &err {
            RestClientError::ServerError { status, .. } => {
                let code = status.as_u16();
                if code == 403 || code == 404 || code == 501 {
                    TeamApiError::Unavailable(err.to_string())
                } else {
                    TeamApiError::Other(err.to_string())
                }
            }
            RestClientError::Auth(_) => TeamApiError::Unavailable(err.to_string()),
            _ => TeamApiError::Other(err.to_string()),
        }
    }
}

#[async_trait]
impl TeamApi for ah_rest_client::RestClient {
    async fn list_teams(&self, org: &str) -> Result<Vec<Team>, TeamApiError> {
        Ok(ah_rest_client::RestClient::list_teams(self, org).await?)
    }

    async fn create_team(&self, org: &str, name: &str) -> Result<Team, TeamApiError> {
        let req = CreateTeamRequest {
            name: name.to_string(),
            slug: None,
        };
        Ok(ah_rest_client::RestClient::create_team(self, org, &req).await?)
    }

    async fn rename_team(&self, org: &str, team: &str, name: &str) -> Result<Team, TeamApiError> {
        let req = RenameTeamRequest {
            name: name.to_string(),
        };
        Ok(ah_rest_client::RestClient::rename_team(self, org, team, &req).await?)
    }

    async fn delete_team(&self, org: &str, team: &str) -> Result<(), TeamApiError> {
        Ok(ah_rest_client::RestClient::delete_team(self, org, team).await?)
    }

    async fn list_team_members(
        &self,
        org: &str,
        team: &str,
    ) -> Result<Vec<TeamMember>, TeamApiError> {
        Ok(ah_rest_client::RestClient::list_team_members(self, org, team).await?)
    }

    async fn add_team_member(
        &self,
        org: &str,
        team: &str,
        user_id: &str,
        role: Option<&str>,
    ) -> Result<TeamMember, TeamApiError> {
        let req = AddTeamMemberRequest {
            user_id: user_id.to_string(),
            role: role.map(|r| r.to_string()),
        };
        Ok(ah_rest_client::RestClient::add_team_member(self, org, team, &req).await?)
    }

    async fn change_team_member_role(
        &self,
        org: &str,
        team: &str,
        user: &str,
        role: &str,
    ) -> Result<TeamMember, TeamApiError> {
        let req = ChangeTeamMemberRoleRequest {
            role: role.to_string(),
        };
        Ok(
            ah_rest_client::RestClient::change_team_member_role(self, org, team, user, &req)
                .await?,
        )
    }

    async fn remove_team_member(
        &self,
        org: &str,
        team: &str,
        user: &str,
    ) -> Result<(), TeamApiError> {
        Ok(ah_rest_client::RestClient::remove_team_member(self, org, team, user).await?)
    }
}

/// A team member role (`team_admin | member | viewer`), with a stable cycle
/// order for the "change role" keybinding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamRole {
    Admin,
    Member,
    Viewer,
}

impl TeamRole {
    /// The wire spelling used by the platform endpoints.
    pub fn as_wire(&self) -> &'static str {
        match self {
            TeamRole::Admin => "team_admin",
            TeamRole::Member => "member",
            TeamRole::Viewer => "viewer",
        }
    }

    /// Parse a wire role, defaulting unknown values to `member`.
    pub fn from_wire(s: &str) -> TeamRole {
        match s {
            "team_admin" => TeamRole::Admin,
            "viewer" => TeamRole::Viewer,
            _ => TeamRole::Member,
        }
    }

    /// The next role in the cycle (`team_admin → member → viewer → team_admin`).
    pub fn cycle(&self) -> TeamRole {
        match self {
            TeamRole::Admin => TeamRole::Member,
            TeamRole::Member => TeamRole::Viewer,
            TeamRole::Viewer => TeamRole::Admin,
        }
    }
}

/// Which prompt is currently collecting text input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamInputKind {
    /// Prompt for a new team's name.
    CreateTeam,
    /// Prompt for the selected team's new name.
    RenameTeam,
    /// Prompt for a user id to add to the expanded team.
    AddMember,
}

impl TeamInputKind {
    /// The prompt label rendered above the input line.
    pub fn prompt(&self) -> &'static str {
        match self {
            TeamInputKind::CreateTeam => "New team name:",
            TeamInputKind::RenameTeam => "Rename team to:",
            TeamInputKind::AddMember => "Add member (user id):",
        }
    }
}

/// An active text prompt (create / rename / add-member).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamInput {
    pub kind: TeamInputKind,
    pub buffer: String,
}

/// The async action a key event asks the caller to perform. Key handling is
/// synchronous (like `share_modal`); the REST call is done by
/// [`perform_team_intent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamIntent {
    /// (Re)load the team list.
    Refresh,
    /// Expand a team and load its roster.
    Expand(String),
    /// Create a team with the given name.
    CreateTeam(String),
    /// Rename a team.
    RenameTeam { team: String, name: String },
    /// Delete a team.
    DeleteTeam(String),
    /// Add a member (by user id) to a team.
    AddMember { team: String, user_id: String },
    /// Change a member's role.
    ChangeRole {
        team: String,
        user: String,
        role: String,
    },
    /// Remove a member from a team.
    RemoveMember { team: String, user: String },
}

/// The Teams tab view-model state. Self-contained and headless-testable.
#[derive(Debug, Clone, Default)]
pub struct TeamsTabState {
    /// The active org id this tab scopes to. `None` (no org context) gates the
    /// tab to the unavailable notice.
    pub org: Option<String>,
    /// The org's teams (name / slug / member count).
    pub teams: Vec<Team>,
    /// Selected team index within `teams`.
    pub selected: usize,
    /// The index of the currently expanded team (its roster is shown), if any.
    pub expanded: Option<usize>,
    /// The expanded team's member roster.
    pub members: Vec<TeamMember>,
    /// Selected member index within `members` (when the roster is focused).
    pub member_selected: usize,
    /// Whether keyboard focus is on the roster (vs. the team list).
    pub roster_focused: bool,
    /// The gating notice when team management is unavailable.
    pub notice: Option<String>,
    /// A transient one-line status / action-feedback message.
    pub status: Option<String>,
    /// The active text prompt, if any.
    pub input: Option<TeamInput>,
}

impl TeamsTabState {
    /// Build a Teams tab bound to `org` (or `None` for no org context).
    pub fn new(org: Option<String>) -> Self {
        Self {
            org,
            ..Default::default()
        }
    }

    /// Whether the tab is currently gated to the unavailable notice.
    pub fn is_gated(&self) -> bool {
        self.notice.is_some()
    }

    /// The currently selected team, if any.
    pub fn selected_team(&self) -> Option<&Team> {
        self.teams.get(self.selected)
    }

    /// The currently selected roster member, if any.
    pub fn selected_member(&self) -> Option<&TeamMember> {
        self.members.get(self.member_selected)
    }

    /// Number of navigable rows in the current focus (team list or roster).
    fn active_len(&self) -> usize {
        if self.roster_focused {
            self.members.len()
        } else {
            self.teams.len()
        }
    }

    /// Replace the team list from a fresh listing, keeping the selection in range.
    pub fn apply_teams(&mut self, teams: Vec<Team>) {
        self.teams = teams;
        self.notice = None;
        if self.selected >= self.teams.len() {
            self.selected = self.teams.len().saturating_sub(1);
        }
        // Keep the expanded index coherent with the refreshed list.
        if let Some(exp) = self.expanded {
            if exp >= self.teams.len() {
                self.expanded = None;
                self.members.clear();
                self.roster_focused = false;
            }
        }
    }

    /// Replace the expanded roster from a fresh listing.
    pub fn apply_members(&mut self, members: Vec<TeamMember>) {
        self.members = members;
        if self.member_selected >= self.members.len() {
            self.member_selected = self.members.len().saturating_sub(1);
        }
    }

    /// Gate the tab: hide the list and show the unavailable notice.
    pub fn apply_gated(&mut self) {
        self.notice = Some(TEAM_UNAVAILABLE_NOTICE.to_string());
        self.teams.clear();
        self.members.clear();
        self.expanded = None;
        self.roster_focused = false;
        self.selected = 0;
        self.member_selected = 0;
    }

    /// Handle a key event, returning a [`TeamIntent`] when the caller must
    /// perform an async REST action; `None` for local-only state changes.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<TeamIntent> {
        // While a text prompt is open, route input to it.
        if self.input.is_some() {
            return self.handle_input_key(key);
        }

        // When gated, only a refresh (to re-check availability) is meaningful.
        if self.is_gated() {
            if matches!(key.code, KeyCode::Char('g') | KeyCode::F(5)) {
                return Some(TeamIntent::Refresh);
            }
            return None;
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                if self.member_selected > 0 && self.roster_focused {
                    self.member_selected -= 1;
                } else if !self.roster_focused && self.selected > 0 {
                    self.selected -= 1;
                }
                None
            }
            KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                let len = self.active_len();
                if self.roster_focused {
                    if self.member_selected + 1 < len {
                        self.member_selected += 1;
                    }
                } else if self.selected + 1 < len {
                    self.selected += 1;
                }
                None
            }
            KeyCode::Tab => {
                // Toggle focus between the team list and the expanded roster.
                if self.expanded == Some(self.selected) && !self.members.is_empty() {
                    self.roster_focused = !self.roster_focused;
                }
                None
            }
            KeyCode::Enter | KeyCode::Char(' ') if key.modifiers.is_empty() => {
                // Expand / collapse the selected team (loads its roster).
                if self.roster_focused {
                    return None;
                }
                if self.expanded == Some(self.selected) {
                    // Collapse.
                    self.expanded = None;
                    self.members.clear();
                    self.roster_focused = false;
                    None
                } else if let Some(team) = self.selected_team() {
                    let id = team.id.clone();
                    self.expanded = Some(self.selected);
                    self.member_selected = 0;
                    self.roster_focused = false;
                    Some(TeamIntent::Expand(id))
                } else {
                    None
                }
            }
            KeyCode::Char('c') if key.modifiers.is_empty() => {
                self.input = Some(TeamInput {
                    kind: TeamInputKind::CreateTeam,
                    buffer: String::new(),
                });
                None
            }
            KeyCode::Char('e') if key.modifiers.is_empty() => {
                // Rename the selected team.
                if self.selected_team().is_some() {
                    self.input = Some(TeamInput {
                        kind: TeamInputKind::RenameTeam,
                        buffer: String::new(),
                    });
                }
                None
            }
            KeyCode::Char('x') if key.modifiers.is_empty() => {
                self.selected_team().map(|t| TeamIntent::DeleteTeam(t.id.clone()))
            }
            KeyCode::Char('a') if key.modifiers.is_empty() => {
                // Add a member — requires a team whose roster is expanded.
                if self.expanded == Some(self.selected) {
                    self.input = Some(TeamInput {
                        kind: TeamInputKind::AddMember,
                        buffer: String::new(),
                    });
                }
                None
            }
            KeyCode::Char('r') if key.modifiers.is_empty() => {
                // Cycle the selected member's role.
                let team = self.selected_team()?.id.clone();
                let member = self.selected_member()?;
                let next = TeamRole::from_wire(&member.role).cycle();
                Some(TeamIntent::ChangeRole {
                    team,
                    user: member.user_id.clone(),
                    role: next.as_wire().to_string(),
                })
            }
            KeyCode::Char('d') | KeyCode::Delete if key.modifiers.is_empty() => {
                let team = self.selected_team()?.id.clone();
                let member = self.selected_member()?;
                Some(TeamIntent::RemoveMember {
                    team,
                    user: member.user_id.clone(),
                })
            }
            _ => None,
        }
    }

    /// Handle a key while a text prompt is open.
    fn handle_input_key(&mut self, key: KeyEvent) -> Option<TeamIntent> {
        let kind = self.input.as_ref()?.kind;
        match key.code {
            KeyCode::Esc => {
                self.input = None;
                None
            }
            KeyCode::Backspace => {
                if let Some(input) = self.input.as_mut() {
                    input.buffer.pop();
                }
                None
            }
            KeyCode::Enter => {
                let buffer = self.input.as_ref()?.buffer.trim().to_string();
                self.input = None;
                if buffer.is_empty() {
                    return None;
                }
                match kind {
                    TeamInputKind::CreateTeam => Some(TeamIntent::CreateTeam(buffer)),
                    TeamInputKind::RenameTeam => {
                        self.selected_team().map(|t| TeamIntent::RenameTeam {
                            team: t.id.clone(),
                            name: buffer,
                        })
                    }
                    TeamInputKind::AddMember => {
                        self.selected_team().map(|t| TeamIntent::AddMember {
                            team: t.id.clone(),
                            user_id: buffer,
                        })
                    }
                }
            }
            KeyCode::Char(c) => {
                if let Some(input) = self.input.as_mut() {
                    input.buffer.push(c);
                }
                None
            }
            _ => None,
        }
    }
}

/// (Re)load the team list, gating the tab on `Unavailable` / no-org.
pub async fn teams_refresh(state: &mut TeamsTabState, api: &dyn TeamApi) {
    let Some(org) = state.org.clone() else {
        state.apply_gated();
        return;
    };
    match api.list_teams(&org).await {
        Ok(teams) => state.apply_teams(teams),
        Err(TeamApiError::Unavailable(_)) => state.apply_gated(),
        Err(TeamApiError::Other(e)) => state.status = Some(format!("Failed to load teams: {e}")),
    }
}

/// Load (or reload) the roster for `team_id` into the expanded state.
pub async fn team_load_roster(state: &mut TeamsTabState, api: &dyn TeamApi, team_id: &str) {
    let Some(org) = state.org.clone() else {
        state.apply_gated();
        return;
    };
    match api.list_team_members(&org, team_id).await {
        Ok(members) => state.apply_members(members),
        Err(TeamApiError::Unavailable(_)) => state.apply_gated(),
        Err(TeamApiError::Other(e)) => state.status = Some(format!("Failed to load roster: {e}")),
    }
}

/// Perform an admin [`TeamIntent`] via the seam, then refresh the affected model
/// (the team list, and the roster if a team is expanded). This is the single
/// async entry point shared by the TUI loop and tests.
pub async fn perform_team_intent(state: &mut TeamsTabState, api: &dyn TeamApi, intent: TeamIntent) {
    let Some(org) = state.org.clone() else {
        state.apply_gated();
        return;
    };

    // Run the mutating call; on Unavailable gate, on Other surface a status.
    let result: Result<(), TeamApiError> = match &intent {
        TeamIntent::Refresh => Ok(()),
        TeamIntent::Expand(id) => {
            team_load_roster(state, api, id).await;
            return;
        }
        TeamIntent::CreateTeam(name) => api.create_team(&org, name).await.map(|_| ()),
        TeamIntent::RenameTeam { team, name } => {
            api.rename_team(&org, team, name).await.map(|_| ())
        }
        TeamIntent::DeleteTeam(team) => api.delete_team(&org, team).await,
        TeamIntent::AddMember { team, user_id } => {
            api.add_team_member(&org, team, user_id, None).await.map(|_| ())
        }
        TeamIntent::ChangeRole { team, user, role } => {
            api.change_team_member_role(&org, team, user, role).await.map(|_| ())
        }
        TeamIntent::RemoveMember { team, user } => api.remove_team_member(&org, team, user).await,
    };

    match result {
        Ok(()) => {
            state.status = Some(action_ok_message(&intent));
            // Refresh the team list (member counts / names / membership may have
            // changed), then reload the expanded roster if any.
            teams_refresh(state, api).await;
            if !state.is_gated() {
                if let Some(exp) = state.expanded {
                    if let Some(team) = state.teams.get(exp) {
                        let id = team.id.clone();
                        team_load_roster(state, api, &id).await;
                    }
                }
            }
        }
        Err(TeamApiError::Unavailable(_)) => state.apply_gated(),
        Err(TeamApiError::Other(e)) => state.status = Some(format!("Action failed: {e}")),
    }
}

/// A short success message for the status line after an admin action.
fn action_ok_message(intent: &TeamIntent) -> String {
    match intent {
        TeamIntent::Refresh => "Refreshed".to_string(),
        TeamIntent::Expand(_) => "Loaded roster".to_string(),
        TeamIntent::CreateTeam(name) => format!("Created team {name}"),
        TeamIntent::RenameTeam { name, .. } => format!("Renamed team to {name}"),
        TeamIntent::DeleteTeam(_) => "Deleted team".to_string(),
        TeamIntent::AddMember { user_id, .. } => format!("Added member {user_id}"),
        TeamIntent::ChangeRole { role, .. } => format!("Changed role to {role}"),
        TeamIntent::RemoveMember { .. } => "Removed member".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn team(id: &str, name: &str, count: i64) -> Team {
        Team {
            id: id.to_string(),
            name: name.to_string(),
            slug: name.to_lowercase().replace(' ', "-"),
            status: "active".to_string(),
            member_count: count,
        }
    }

    fn member(user: &str, role: &str) -> TeamMember {
        TeamMember {
            user_id: user.to_string(),
            email: format!("{user}@example.com"),
            name: Some(user.to_string()),
            role: role.to_string(),
        }
    }

    /// A fake [`TeamApi`] recording calls and serving a scripted in-memory org.
    #[derive(Default, Clone)]
    struct FakeTeamApi {
        teams: Arc<Mutex<Vec<Team>>>,
        members: Arc<Mutex<Vec<TeamMember>>>,
        calls: Arc<Mutex<Vec<String>>>,
        /// When true, every call reports the surface as unavailable (admin-gated).
        unavailable: bool,
    }

    #[async_trait]
    impl TeamApi for FakeTeamApi {
        async fn list_teams(&self, _org: &str) -> Result<Vec<Team>, TeamApiError> {
            self.calls.lock().unwrap().push("list_teams".to_string());
            if self.unavailable {
                return Err(TeamApiError::Unavailable("gated".to_string()));
            }
            Ok(self.teams.lock().unwrap().clone())
        }
        async fn create_team(&self, _org: &str, name: &str) -> Result<Team, TeamApiError> {
            self.calls.lock().unwrap().push(format!("create_team:{name}"));
            if self.unavailable {
                return Err(TeamApiError::Unavailable("gated".to_string()));
            }
            let t = team(&format!("team-{name}"), name, 0);
            self.teams.lock().unwrap().push(t.clone());
            Ok(t)
        }
        async fn rename_team(
            &self,
            _org: &str,
            team_id: &str,
            name: &str,
        ) -> Result<Team, TeamApiError> {
            self.calls.lock().unwrap().push(format!("rename_team:{team_id}:{name}"));
            let mut teams = self.teams.lock().unwrap();
            if let Some(t) = teams.iter_mut().find(|t| t.id == team_id) {
                t.name = name.to_string();
                return Ok(t.clone());
            }
            Err(TeamApiError::Other("no such team".to_string()))
        }
        async fn delete_team(&self, _org: &str, team_id: &str) -> Result<(), TeamApiError> {
            self.calls.lock().unwrap().push(format!("delete_team:{team_id}"));
            self.teams.lock().unwrap().retain(|t| t.id != team_id);
            Ok(())
        }
        async fn list_team_members(
            &self,
            _org: &str,
            team_id: &str,
        ) -> Result<Vec<TeamMember>, TeamApiError> {
            self.calls.lock().unwrap().push(format!("list_team_members:{team_id}"));
            if self.unavailable {
                return Err(TeamApiError::Unavailable("gated".to_string()));
            }
            Ok(self.members.lock().unwrap().clone())
        }
        async fn add_team_member(
            &self,
            _org: &str,
            team_id: &str,
            user_id: &str,
            role: Option<&str>,
        ) -> Result<TeamMember, TeamApiError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("add_team_member:{team_id}:{user_id}:{role:?}"));
            let m = member(user_id, role.unwrap_or("member"));
            self.members.lock().unwrap().push(m.clone());
            Ok(m)
        }
        async fn change_team_member_role(
            &self,
            _org: &str,
            team_id: &str,
            user: &str,
            role: &str,
        ) -> Result<TeamMember, TeamApiError> {
            self.calls.lock().unwrap().push(format!("change_role:{team_id}:{user}:{role}"));
            let mut members = self.members.lock().unwrap();
            if let Some(m) = members.iter_mut().find(|m| m.user_id == user) {
                m.role = role.to_string();
                return Ok(m.clone());
            }
            Err(TeamApiError::Other("no such member".to_string()))
        }
        async fn remove_team_member(
            &self,
            _org: &str,
            team_id: &str,
            user: &str,
        ) -> Result<(), TeamApiError> {
            self.calls.lock().unwrap().push(format!("remove_member:{team_id}:{user}"));
            self.members.lock().unwrap().retain(|m| m.user_id != user);
            Ok(())
        }
    }

    #[test]
    fn role_cycles_admin_member_viewer() {
        assert_eq!(TeamRole::Admin.cycle(), TeamRole::Member);
        assert_eq!(TeamRole::Member.cycle(), TeamRole::Viewer);
        assert_eq!(TeamRole::Viewer.cycle(), TeamRole::Admin);
        assert_eq!(TeamRole::from_wire("team_admin"), TeamRole::Admin);
        assert_eq!(TeamRole::from_wire("nonsense"), TeamRole::Member);
    }

    #[tokio::test]
    async fn refresh_lists_teams() {
        let api = FakeTeamApi::default();
        api.teams.lock().unwrap().push(team("t1", "Platform", 3));
        let mut state = TeamsTabState::new(Some("org1".to_string()));
        teams_refresh(&mut state, &api).await;
        assert_eq!(state.teams.len(), 1);
        assert_eq!(state.teams[0].name, "Platform");
        assert!(!state.is_gated());
    }

    #[tokio::test]
    async fn no_org_context_gates() {
        let api = FakeTeamApi::default();
        let mut state = TeamsTabState::new(None);
        teams_refresh(&mut state, &api).await;
        assert!(state.is_gated());
        assert_eq!(state.notice.as_deref(), Some(TEAM_UNAVAILABLE_NOTICE));
    }
}
