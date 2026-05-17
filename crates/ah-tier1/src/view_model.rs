// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{collections::BTreeMap, path::Path};

use ah_core::{EmptyWorkspaceFilesEnumerator, RepositoryFile, WorkspaceFilesEnumerator};
use ah_repo::VcsRepo;
use ah_workflows::{
    WorkflowCommand, WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator,
};
use futures::StreamExt;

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
    pub validation_state: ValidationState,
}

/// Validation state rendered by repository and branch selector rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationState {
    Checking,
    Valid,
    Invalid,
}

impl ValidationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Valid => "valid",
            Self::Invalid => "invalid",
        }
    }
}

/// Static repository-file metadata consumed by `@` autocomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAutocompleteDefinition {
    pub path: String,
    pub detail: String,
}

impl From<RepositoryFile> for FileAutocompleteDefinition {
    fn from(file: RepositoryFile) -> Self {
        Self {
            path: file.path,
            detail: file.detail.unwrap_or_else(|| "Repository file".to_owned()),
        }
    }
}

/// Static workflow metadata consumed by `/` autocomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowAutocompleteDefinition {
    pub name: String,
    pub detail: String,
}

impl From<WorkflowCommand> for WorkflowAutocompleteDefinition {
    fn from(command: WorkflowCommand) -> Self {
        Self {
            name: command.name,
            detail: command.description.unwrap_or_else(|| "Workflow command".to_owned()),
        }
    }
}

/// Synchronous autocomplete snapshot used by the Slint launcher.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutocompleteSnapshot {
    pub files: Vec<FileAutocompleteDefinition>,
    pub workflows: Vec<WorkflowAutocompleteDefinition>,
}

impl AutocompleteSnapshot {
    pub fn new(
        files: Vec<FileAutocompleteDefinition>,
        workflows: Vec<WorkflowAutocompleteDefinition>,
    ) -> Self {
        Self { files, workflows }
    }

    pub async fn from_enumerators(
        workspace_files: &dyn WorkspaceFilesEnumerator,
        workspace_workflows: &dyn WorkspaceWorkflowsEnumerator,
    ) -> anyhow::Result<Self> {
        let mut file_stream = workspace_files.stream_repository_files().await?;
        let mut files = Vec::new();
        while let Some(file) = file_stream.next().await {
            files.push(file?.into());
        }

        let workflows = workspace_workflows
            .enumerate_workflow_commands()
            .await?
            .into_iter()
            .map(Into::into)
            .collect();

        Ok(Self { files, workflows })
    }

    pub fn from_workspace_path(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let workflow_config = WorkflowConfig::default();

        match VcsRepo::new(path.as_ref()) {
            Ok(repo) => {
                let workflow_processor = WorkflowProcessor::for_repo(workflow_config, repo.root())
                    .unwrap_or_else(|_| WorkflowProcessor::new(WorkflowConfig::default()));
                runtime.block_on(Self::from_enumerators(&repo, &workflow_processor))
            }
            Err(_) => {
                let workspace_files = EmptyWorkspaceFilesEnumerator;
                let workflow_processor = WorkflowProcessor::new(workflow_config);
                runtime.block_on(Self::from_enumerators(
                    &workspace_files,
                    &workflow_processor,
                ))
            }
        }
    }
}

/// The active autocomplete source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocompleteKind {
    File,
    Workflow,
}

impl AutocompleteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Workflow => "workflow",
        }
    }
}

/// Render-ready autocomplete row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocompleteOptionView {
    pub label: String,
    pub detail: String,
    pub replacement: String,
    pub kind: AutocompleteKind,
    pub highlighted: bool,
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
    pub validation_state: ValidationState,
}

/// Testable state and behavior for the M12d coding-task selector skeleton.
#[derive(Debug, Clone)]
pub struct LauncherViewModel {
    agents: Vec<AgentDefinition>,
    repos: Vec<RepoDefinition>,
    autocomplete: AutocompleteSnapshot,
    selected_agents: BTreeMap<String, i32>,
    agent_filter: String,
    highlighted_agent: usize,
    selected_repo_id: String,
    selected_branch_id: String,
    active_autocomplete: Option<ActiveAutocomplete>,
    submit_count: u64,
    last_submitted_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveAutocomplete {
    kind: AutocompleteKind,
    token: PromptToken,
    token_text: String,
    rows: Vec<AutocompleteCandidate>,
    selected: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PromptToken {
    start: usize,
    end: usize,
    trigger: char,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AutocompleteCandidate {
    label: String,
    detail: String,
    replacement: String,
    kind: AutocompleteKind,
    score: usize,
}

/// Result of handling Enter in the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptEnterResult {
    Submitted,
    AutocompleteAccepted { prompt: String },
}

impl LauncherViewModel {
    pub fn fixture() -> Self {
        Self::fixture_with_autocomplete(Self::fixture_autocomplete_snapshot())
    }

    pub fn current_workspace_fixture() -> Self {
        let autocomplete = std::env::current_dir()
            .ok()
            .and_then(|cwd| AutocompleteSnapshot::from_workspace_path(cwd).ok())
            .unwrap_or_else(Self::fixture_autocomplete_snapshot);
        Self::fixture_with_autocomplete(autocomplete)
    }

    fn fixture_with_autocomplete(autocomplete: AutocompleteSnapshot) -> Self {
        Self::new_with_autocomplete(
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
                            validation_state: ValidationState::Checking,
                        },
                        BranchDefinition {
                            id: "main".to_owned(),
                            name: "main".to_owned(),
                            detail: "base branch".to_owned(),
                            validation_state: ValidationState::Valid,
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
                            validation_state: ValidationState::Checking,
                        },
                        BranchDefinition {
                            id: "nix".to_owned(),
                            name: "nix".to_owned(),
                            detail: "home-manager sources".to_owned(),
                            validation_state: ValidationState::Valid,
                        },
                    ],
                },
            ],
            autocomplete,
        )
    }

    fn fixture_autocomplete_snapshot() -> AutocompleteSnapshot {
        AutocompleteSnapshot::new(
            vec![
                FileAutocompleteDefinition {
                    path: "crates/ah-tier1/src/lib.rs".to_owned(),
                    detail: "Tracked file".to_owned(),
                },
                FileAutocompleteDefinition {
                    path: "crates/ah-tier1/src/view_model.rs".to_owned(),
                    detail: "Tracked file".to_owned(),
                },
                FileAutocompleteDefinition {
                    path: "specs/Public/Auto-Daemonization.status.md".to_owned(),
                    detail: "Tracked file".to_owned(),
                },
            ],
            vec![
                WorkflowAutocompleteDefinition {
                    name: "test-rust".to_owned(),
                    detail: "Run Rust tests".to_owned(),
                },
                WorkflowAutocompleteDefinition {
                    name: "lint-rust".to_owned(),
                    detail: "Run Rust lints".to_owned(),
                },
            ],
        )
    }

    pub fn new(agents: Vec<AgentDefinition>, repos: Vec<RepoDefinition>) -> Self {
        Self::new_with_autocomplete(agents, repos, AutocompleteSnapshot::default())
    }

    pub fn new_with_autocomplete(
        agents: Vec<AgentDefinition>,
        repos: Vec<RepoDefinition>,
        autocomplete: AutocompleteSnapshot,
    ) -> Self {
        let selected_repo_id = repos.first().map(|repo| repo.id.clone()).unwrap_or_default();
        let selected_branch_id = repos
            .first()
            .and_then(|repo| repo.branches.first())
            .map(|branch| branch.id.clone())
            .unwrap_or_default();

        Self {
            agents,
            repos,
            autocomplete,
            selected_agents: BTreeMap::new(),
            agent_filter: String::new(),
            highlighted_agent: 0,
            selected_repo_id,
            selected_branch_id,
            active_autocomplete: None,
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

    pub fn set_repo_validation_state(&mut self, repo_id: &str, state: ValidationState) -> bool {
        let Some(repo) = self.repos.iter_mut().find(|repo| repo.id == repo_id) else {
            return false;
        };
        for branch in &mut repo.branches {
            branch.validation_state = state;
        }
        true
    }

    pub fn set_branch_validation_state(
        &mut self,
        repo_id: &str,
        branch_id: &str,
        state: ValidationState,
    ) -> bool {
        let Some(branch) = self
            .repos
            .iter_mut()
            .find(|repo| repo.id == repo_id)
            .and_then(|repo| repo.branches.iter_mut().find(|branch| branch.id == branch_id))
        else {
            return false;
        };
        branch.validation_state = state;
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

    pub fn update_prompt_autocomplete(&mut self, prompt: &str) {
        self.update_prompt_autocomplete_at(prompt, prompt.len());
    }

    pub fn update_prompt_autocomplete_at(&mut self, prompt: &str, cursor: usize) {
        let cursor = cursor.min(prompt.len());
        let Some(token) = active_prompt_token(prompt, cursor) else {
            self.active_autocomplete = None;
            return;
        };

        let kind = match token.trigger {
            '@' => AutocompleteKind::File,
            '/' => AutocompleteKind::Workflow,
            _ => {
                self.active_autocomplete = None;
                return;
            }
        };

        let query = prompt[token.start + token.trigger.len_utf8()..token.end].to_owned();
        let token_text = prompt[token.start..token.end].to_owned();
        let rows = self.autocomplete_candidates(kind, &query);
        if rows.is_empty() {
            self.active_autocomplete = None;
            return;
        }

        let selected = self
            .active_autocomplete
            .as_ref()
            .filter(|active| active.kind == kind)
            .map(|active| active.selected.min(rows.len() - 1))
            .unwrap_or(0);
        self.active_autocomplete = Some(ActiveAutocomplete {
            kind,
            token,
            token_text,
            rows,
            selected,
        });
    }

    pub fn autocomplete_visible(&self) -> bool {
        self.active_autocomplete.is_some()
    }

    pub fn autocomplete_options(&self) -> Vec<AutocompleteOptionView> {
        self.active_autocomplete
            .as_ref()
            .map(|active| {
                active
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(index, candidate)| AutocompleteOptionView {
                        label: candidate.label.clone(),
                        detail: candidate.detail.clone(),
                        replacement: candidate.replacement.clone(),
                        kind: candidate.kind,
                        highlighted: index == active.selected,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn autocomplete_ghost_text(&self, _prompt: &str) -> String {
        let Some(active) = &self.active_autocomplete else {
            return String::new();
        };
        let Some(candidate) = active.rows.get(active.selected) else {
            return String::new();
        };

        if let Some(suffix) = candidate.replacement.strip_prefix(&active.token_text) {
            suffix.to_owned()
        } else {
            candidate.replacement.clone()
        }
    }

    pub fn navigate_autocomplete(&mut self, delta: i32) {
        let Some(active) = &mut self.active_autocomplete else {
            return;
        };
        if active.rows.is_empty() {
            active.selected = 0;
            return;
        }
        let current = active.selected.min(active.rows.len() - 1) as i32;
        active.selected = (current + delta).clamp(0, active.rows.len() as i32 - 1) as usize;
    }

    pub fn accept_autocomplete(&mut self, prompt: &str) -> Option<String> {
        let active = self.active_autocomplete.take()?;
        let candidate = active.rows.get(active.selected)?;
        let mut next = String::new();
        next.push_str(&prompt[..active.token.start]);
        next.push_str(&candidate.replacement);
        next.push_str(&prompt[active.token.end..]);
        Some(next)
    }

    pub fn dismiss_autocomplete(&mut self) {
        self.active_autocomplete = None;
    }

    pub fn handle_prompt_enter(&mut self, prompt: &str) -> PromptEnterResult {
        if let Some(prompt) = self.accept_autocomplete(prompt) {
            PromptEnterResult::AutocompleteAccepted { prompt }
        } else {
            self.request_submit(prompt);
            PromptEnterResult::Submitted
        }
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
                validation_state: repo_validation_state(repo),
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
                        validation_state: branch.validation_state,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn selected_repo(&self) -> Option<&RepoDefinition> {
        self.repos.iter().find(|repo| repo.id == self.selected_repo_id)
    }

    fn autocomplete_candidates(
        &self,
        kind: AutocompleteKind,
        query: &str,
    ) -> Vec<AutocompleteCandidate> {
        let mut candidates = match kind {
            AutocompleteKind::File => self
                .autocomplete
                .files
                .iter()
                .filter_map(|file| {
                    fuzzy_score(query, &[&file.path]).map(|score| AutocompleteCandidate {
                        label: file.path.clone(),
                        detail: file.detail.clone(),
                        replacement: format!("@{}", file.path),
                        kind,
                        score,
                    })
                })
                .collect::<Vec<_>>(),
            AutocompleteKind::Workflow => self
                .autocomplete
                .workflows
                .iter()
                .filter_map(|workflow| {
                    fuzzy_score(query, &[&workflow.name, &workflow.detail]).map(|score| {
                        AutocompleteCandidate {
                            label: workflow.name.clone(),
                            detail: workflow.detail.clone(),
                            replacement: format!("/{}", workflow.name),
                            kind,
                            score,
                        }
                    })
                })
                .collect::<Vec<_>>(),
        };

        candidates.sort_by(|left, right| {
            left.score.cmp(&right.score).then_with(|| left.label.cmp(&right.label))
        });
        candidates.truncate(6);
        candidates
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

fn repo_validation_state(repo: &RepoDefinition) -> ValidationState {
    if repo
        .branches
        .iter()
        .any(|branch| branch.validation_state == ValidationState::Invalid)
    {
        ValidationState::Invalid
    } else if repo
        .branches
        .iter()
        .any(|branch| branch.validation_state == ValidationState::Checking)
    {
        ValidationState::Checking
    } else {
        ValidationState::Valid
    }
}

fn active_prompt_token(prompt: &str, cursor: usize) -> Option<PromptToken> {
    if cursor > prompt.len() || !prompt.is_char_boundary(cursor) {
        return None;
    }

    let start = prompt[..cursor]
        .char_indices()
        .rev()
        .find_map(|(index, ch)| ch.is_whitespace().then_some(index + ch.len_utf8()))
        .unwrap_or(0);
    let token = &prompt[start..cursor];
    let trigger = token.chars().next()?;
    if matches!(trigger, '@' | '/') {
        Some(PromptToken {
            start,
            end: cursor,
            trigger,
        })
    } else {
        None
    }
}

fn fuzzy_score(query: &str, haystacks: &[&str]) -> Option<usize> {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return Some(0);
    }

    haystacks
        .iter()
        .filter_map(|haystack| fuzzy_score_one(&query, &haystack.to_ascii_lowercase()))
        .min()
}

fn fuzzy_score_one(query: &str, haystack: &str) -> Option<usize> {
    if haystack.starts_with(query) {
        return Some(haystack.len().saturating_sub(query.len()));
    }
    if let Some(position) = haystack
        .rfind('/')
        .and_then(|index| haystack[index + 1..].starts_with(query).then_some(index + 1))
    {
        return Some(20 + position);
    }
    if let Some(position) = haystack.find(query) {
        return Some(40 + position);
    }

    let mut score = 80;
    let mut chars = query.chars();
    let mut needle = chars.next()?;
    for (index, candidate) in haystack.chars().enumerate() {
        if candidate == needle {
            score += index;
            match chars.next() {
                Some(next) => needle = next,
                None => return Some(score),
            }
        }
    }

    None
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

    #[test]
    fn workspace_snapshot_loads_repository_files_and_workflow_commands() {
        let snapshot = AutocompleteSnapshot::from_workspace_path(env!("CARGO_MANIFEST_DIR"))
            .expect("snapshot");

        assert!(
            snapshot
                .files
                .iter()
                .any(|file| file.path == "crates/ah-tier1/src/view_model.rs")
        );
        assert!(
            snapshot
                .workflows
                .iter()
                .any(|workflow| workflow.name == "cargo" || workflow.name == "git")
        );
    }

    #[test]
    fn file_autocomplete_fuzzy_matches_and_inserts_repository_path() {
        let mut model = LauncherViewModel::fixture();

        model.update_prompt_autocomplete("inspect @view");
        let options = model.autocomplete_options();

        assert!(model.autocomplete_visible());
        assert_eq!(options[0].replacement, "@crates/ah-tier1/src/view_model.rs");
        assert_eq!(options[0].kind, AutocompleteKind::File);

        let prompt = model.accept_autocomplete("inspect @view").expect("accepted file");
        assert_eq!(prompt, "inspect @crates/ah-tier1/src/view_model.rs");
    }

    #[test]
    fn workflow_autocomplete_matches_and_inserts_slash_command() {
        let mut model = LauncherViewModel::fixture();

        model.update_prompt_autocomplete("/lint");
        let options = model.autocomplete_options();

        assert!(model.autocomplete_visible());
        assert_eq!(options[0].replacement, "/lint-rust");
        assert_eq!(options[0].kind, AutocompleteKind::Workflow);

        let prompt = model.accept_autocomplete("/lint").expect("accepted workflow");
        assert_eq!(prompt, "/lint-rust");
    }

    #[test]
    fn autocomplete_ghost_text_comes_from_selected_match() {
        let mut model = LauncherViewModel::fixture();

        model.update_prompt_autocomplete("run /te");
        assert_eq!(model.autocomplete_options()[0].replacement, "/test-rust");
        assert_eq!(model.autocomplete_ghost_text("run /te"), "st-rust");

        model.update_prompt_autocomplete("open @view");
        assert_eq!(
            model.autocomplete_ghost_text("open @view"),
            "@crates/ah-tier1/src/view_model.rs"
        );
    }

    #[test]
    fn selector_validation_states_transition_and_reject_unknown_targets() {
        let mut model = LauncherViewModel::fixture();

        assert_eq!(
            model
                .repo_options()
                .into_iter()
                .find(|repo| repo.id == "agent-harbor")
                .expect("agent-harbor repo")
                .validation_state,
            ValidationState::Checking
        );

        assert!(model.set_branch_validation_state(
            "agent-harbor",
            "current",
            ValidationState::Valid
        ));
        assert_eq!(
            model
                .repo_options()
                .into_iter()
                .find(|repo| repo.id == "agent-harbor")
                .expect("agent-harbor repo")
                .validation_state,
            ValidationState::Valid
        );

        assert!(model.set_branch_validation_state(
            "agent-harbor",
            "main",
            ValidationState::Invalid
        ));
        assert_eq!(
            model
                .branch_options()
                .into_iter()
                .find(|branch| branch.id == "main")
                .expect("main branch")
                .validation_state,
            ValidationState::Invalid
        );
        assert!(!model.set_branch_validation_state(
            "agent-harbor",
            "missing",
            ValidationState::Valid
        ));
        assert!(!model.select_branch("nix"));
    }

    #[test]
    fn enter_accepts_autocomplete_before_submitting_prompt() {
        let mut model = LauncherViewModel::fixture();

        model.update_prompt_autocomplete("run /test");
        assert_eq!(
            model.handle_prompt_enter("run /test"),
            PromptEnterResult::AutocompleteAccepted {
                prompt: "run /test-rust".to_owned(),
            }
        );
        assert_eq!(model.submit_count(), 0);

        assert_eq!(
            model.handle_prompt_enter("run /test-rust"),
            PromptEnterResult::Submitted
        );
        assert_eq!(model.submit_count(), 1);
    }
}
