// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::BTreeMap;

/// Static agent metadata consumed by the launcher selector view-model.
///
/// M12d keeps fixture data local, but the type is intentionally daemon-shaped:
/// later milestones can hydrate the same model from real capability discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDefinition {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub version: String,
}

/// Static repository metadata consumed by the launcher selector view-model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoDefinition {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub branches: Vec<BranchDefinition>,
}

/// Static branch metadata for a repository selector row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchDefinition {
    pub id: String,
    pub name: String,
    pub detail: String,
}

/// Render-ready agent option after filtering and keyboard highlighting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentOptionView {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub selected_count: i32,
    pub highlighted: bool,
}

/// Render-ready selected-agent badge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedAgentView {
    pub id: String,
    pub label: String,
    pub count: i32,
}

/// Render-ready repository or branch selector option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorOptionView {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub selected: bool,
}

/// Testable state and behavior for the M12d coding-task selector skeleton.
#[derive(Debug, Clone)]
pub struct LauncherViewModel {
    agents: Vec<AgentDefinition>,
    repos: Vec<RepoDefinition>,
    selected_agents: BTreeMap<String, i32>,
    agent_filter: String,
    highlighted_agent: usize,
    selected_repo_id: String,
    selected_branch_id: String,
    submit_count: u64,
    last_submitted_prompt: Option<String>,
}

impl LauncherViewModel {
    /// Construct the M12d fixture-backed launcher view-model.
    pub fn fixture() -> Self {
        Self::new(
            vec![
                AgentDefinition {
                    id: "codex".to_owned(),
                    name: "Codex CLI".to_owned(),
                    provider: "OpenAI".to_owned(),
                    version: "local".to_owned(),
                },
                AgentDefinition {
                    id: "claude-code".to_owned(),
                    name: "Claude Code".to_owned(),
                    provider: "Anthropic".to_owned(),
                    version: "local".to_owned(),
                },
                AgentDefinition {
                    id: "opencode".to_owned(),
                    name: "OpenCode".to_owned(),
                    provider: "SST".to_owned(),
                    version: "local".to_owned(),
                },
                AgentDefinition {
                    id: "gemini-cli".to_owned(),
                    name: "Gemini CLI".to_owned(),
                    provider: "Google".to_owned(),
                    version: "local".to_owned(),
                },
            ],
            vec![
                RepoDefinition {
                    id: "agent-harbor".to_owned(),
                    name: "agent-harbor".to_owned(),
                    detail: "~/blocksense/agent-harbor".to_owned(),
                    branches: vec![
                        BranchDefinition {
                            id: "current".to_owned(),
                            name: "current branch".to_owned(),
                            detail: "use checked-out branch".to_owned(),
                        },
                        BranchDefinition {
                            id: "main".to_owned(),
                            name: "main".to_owned(),
                            detail: "base branch".to_owned(),
                        },
                    ],
                },
                RepoDefinition {
                    id: "dotfiles".to_owned(),
                    name: "dotfiles".to_owned(),
                    detail: "~/dotfiles".to_owned(),
                    branches: vec![
                        BranchDefinition {
                            id: "current".to_owned(),
                            name: "current branch".to_owned(),
                            detail: "use checked-out branch".to_owned(),
                        },
                        BranchDefinition {
                            id: "nix".to_owned(),
                            name: "nix".to_owned(),
                            detail: "home-manager sources".to_owned(),
                        },
                    ],
                },
            ],
        )
    }

    pub fn new(agents: Vec<AgentDefinition>, repos: Vec<RepoDefinition>) -> Self {
        let selected_repo_id = repos.first().map(|repo| repo.id.clone()).unwrap_or_default();
        let selected_branch_id = repos
            .first()
            .and_then(|repo| repo.branches.first())
            .map(|branch| branch.id.clone())
            .unwrap_or_default();

        Self {
            agents,
            repos,
            selected_agents: BTreeMap::new(),
            agent_filter: String::new(),
            highlighted_agent: 0,
            selected_repo_id,
            selected_branch_id,
            submit_count: 0,
            last_submitted_prompt: None,
        }
    }

    pub fn set_agent_filter(&mut self, filter: impl Into<String>) {
        self.agent_filter = filter.into();
        self.highlighted_agent = 0;
        self.clamp_highlight();
    }

    pub fn agent_filter(&self) -> &str {
        &self.agent_filter
    }

    pub fn navigate_agent(&mut self, delta: i32) {
        let len = self.filtered_agents().len();
        if len == 0 {
            self.highlighted_agent = 0;
            return;
        }

        let current = self.highlighted_agent.min(len - 1) as i32;
        self.highlighted_agent = (current + delta).clamp(0, len as i32 - 1) as usize;
    }

    pub fn add_highlighted_agent(&mut self) {
        self.adjust_highlighted_agent_count(1);
    }

    pub fn adjust_highlighted_agent_count(&mut self, delta: i32) {
        let Some(agent_id) =
            self.filtered_agents().get(self.highlighted_agent).map(|agent| agent.id.clone())
        else {
            return;
        };

        let next = self.selected_agents.get(&agent_id).copied().unwrap_or(0) + delta;
        if next <= 0 {
            self.selected_agents.remove(&agent_id);
        } else {
            self.selected_agents.insert(agent_id, next);
        }
    }

    pub fn select_repo(&mut self, repo_id: &str) -> bool {
        let Some(repo) = self.repos.iter().find(|repo| repo.id == repo_id) else {
            return false;
        };

        self.selected_repo_id = repo.id.clone();
        self.selected_branch_id =
            repo.branches.first().map(|branch| branch.id.clone()).unwrap_or_default();
        true
    }

    pub fn select_branch(&mut self, branch_id: &str) -> bool {
        if self
            .selected_repo()
            .is_some_and(|repo| repo.branches.iter().any(|branch| branch.id == branch_id))
        {
            self.selected_branch_id = branch_id.to_owned();
            true
        } else {
            false
        }
    }

    pub fn selected_repo_id(&self) -> &str {
        &self.selected_repo_id
    }

    pub fn selected_branch_id(&self) -> &str {
        &self.selected_branch_id
    }

    pub fn request_submit(&mut self, prompt: impl Into<String>) {
        self.submit_count += 1;
        self.last_submitted_prompt = Some(prompt.into());
    }

    pub fn submit_count(&self) -> u64 {
        self.submit_count
    }

    pub fn last_submitted_prompt(&self) -> Option<&str> {
        self.last_submitted_prompt.as_deref()
    }

    pub fn agent_options(&self) -> Vec<AgentOptionView> {
        self.filtered_agents()
            .into_iter()
            .enumerate()
            .map(|(index, agent)| AgentOptionView {
                id: agent.id.clone(),
                name: agent.name.clone(),
                detail: format!("{} / {}", agent.provider, agent.version),
                selected_count: self.selected_agents.get(&agent.id).copied().unwrap_or(0),
                highlighted: index == self.highlighted_agent,
            })
            .collect()
    }

    pub fn selected_agent_badges(&self) -> Vec<SelectedAgentView> {
        self.agents
            .iter()
            .filter_map(|agent| {
                self.selected_agents.get(&agent.id).copied().filter(|count| *count > 0).map(
                    |count| SelectedAgentView {
                        id: agent.id.clone(),
                        label: agent.name.clone(),
                        count,
                    },
                )
            })
            .collect()
    }

    pub fn repo_options(&self) -> Vec<SelectorOptionView> {
        self.repos
            .iter()
            .map(|repo| SelectorOptionView {
                id: repo.id.clone(),
                label: repo.name.clone(),
                detail: repo.detail.clone(),
                selected: repo.id == self.selected_repo_id,
            })
            .collect()
    }

    pub fn branch_options(&self) -> Vec<SelectorOptionView> {
        self.selected_repo()
            .map(|repo| {
                repo.branches
                    .iter()
                    .map(|branch| SelectorOptionView {
                        id: branch.id.clone(),
                        label: branch.name.clone(),
                        detail: branch.detail.clone(),
                        selected: branch.id == self.selected_branch_id,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn selected_repo(&self) -> Option<&RepoDefinition> {
        self.repos.iter().find(|repo| repo.id == self.selected_repo_id)
    }

    fn filtered_agents(&self) -> Vec<&AgentDefinition> {
        self.agents
            .iter()
            .filter(|agent| {
                fuzzy_match(
                    &self.agent_filter,
                    &[&agent.id, &agent.name, &agent.provider, &agent.version],
                )
            })
            .collect()
    }

    fn clamp_highlight(&mut self) {
        let len = self.filtered_agents().len();
        if len == 0 {
            self.highlighted_agent = 0;
        } else if self.highlighted_agent >= len {
            self.highlighted_agent = len - 1;
        }
    }
}

fn fuzzy_match(query: &str, haystacks: &[&str]) -> bool {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return true;
    }

    haystacks
        .iter()
        .any(|haystack| fuzzy_match_one(&query, &haystack.to_ascii_lowercase()))
}

fn fuzzy_match_one(query: &str, haystack: &str) -> bool {
    let mut chars = query.chars();
    let Some(mut needle) = chars.next() else {
        return true;
    };

    for candidate in haystack.chars() {
        if candidate == needle {
            match chars.next() {
                Some(next) => needle = next,
                None => return true,
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_filter_navigation_and_count_adjustment_are_stateful() {
        let mut model = LauncherViewModel::fixture();

        model.set_agent_filter("cld");
        assert_eq!(
            model.agent_options().iter().map(|agent| agent.id.as_str()).collect::<Vec<_>>(),
            vec!["claude-code"]
        );

        model.add_highlighted_agent();
        model.adjust_highlighted_agent_count(1);
        assert_eq!(
            model.selected_agent_badges(),
            vec![SelectedAgentView {
                id: "claude-code".to_owned(),
                label: "Claude Code".to_owned(),
                count: 2,
            }]
        );

        model.adjust_highlighted_agent_count(-1);
        assert_eq!(model.selected_agent_badges()[0].count, 1);
        model.adjust_highlighted_agent_count(-1);
        assert!(model.selected_agent_badges().is_empty());
    }

    #[test]
    fn agent_navigation_clamps_to_filtered_results() {
        let mut model = LauncherViewModel::fixture();

        model.navigate_agent(99);
        assert!(model.agent_options().last().expect("last agent").highlighted);

        model.navigate_agent(-99);
        assert!(model.agent_options().first().expect("first agent").highlighted);

        model.set_agent_filter("no matching agent");
        model.navigate_agent(1);
        assert!(model.agent_options().is_empty());
    }

    #[test]
    fn repo_selection_resets_branch_and_rejects_foreign_branches() {
        let mut model = LauncherViewModel::fixture();

        assert_eq!(model.selected_repo_id(), "agent-harbor");
        assert!(model.select_branch("main"));
        assert_eq!(model.selected_branch_id(), "main");

        assert!(model.select_repo("dotfiles"));
        assert_eq!(model.selected_repo_id(), "dotfiles");
        assert_eq!(model.selected_branch_id(), "current");
        assert!(model.branch_options().iter().any(|branch| branch.id == "nix"));

        assert!(!model.select_branch("main"));
        assert_eq!(model.selected_branch_id(), "current");
        assert!(model.select_branch("nix"));
        assert_eq!(model.selected_branch_id(), "nix");
    }

    #[test]
    fn submit_request_records_prompt_without_launching_daemon() {
        let mut model = LauncherViewModel::fixture();

        model.request_submit("fix the failing test");

        assert_eq!(model.submit_count(), 1);
        assert_eq!(model.last_submitted_prompt(), Some("fix the failing test"));
    }
}
