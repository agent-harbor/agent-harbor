// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor cloud agents (and Grok Build, which runs on them) as a
//! [`CloudService`] (`specs/Cloud-Environments.md` § Per-service routes, §
//! The `CloudService` trait and the registry; milestone CENV-M5).
//!
//! Routes (Cursor's public OpenAPI, v1, read 2026-12-17):
//!
//! * **environment write**: the rendered `.cursor/environment.json` is the
//!   environment's `environmentJson`. [`CursorService::apply_environment`]
//!   replaces it on the bound environment (`PATCH /v1/environments/{id}`),
//!   adopts an existing environment of the same name, or creates one
//!   (`POST /v1/environments`), then starts a build so the next agent
//!   starts from an image whose `install` (the setup script, which restores
//!   the bundle) already ran. The binding store calls it only when the
//!   rendered digest changed ([`crate::binding::apply`]). The setup script it
//!   runs (`.cursor/ah-setup.sh`) is a committed artifact: render writes it,
//!   the repository carries it.
//! * **launch**: `POST /v1/agents` in the bound environment (by name), or on
//!   the task's repositories when no environment is bound; Cursor opens a
//!   pull request when the run ends (`autoCreatePR`). Without an API key,
//!   [`grok_cli::GrokCloudCli`] launches through `grok cloud send`.
//! * **follow**: the agent's newest run (`GET /v1/agents/{id}`, then its
//!   `latestRunId`); [`run_state`] maps its status onto the fixed states.
//! * **send**: a follow-up run, or a steer when a run is active.
//! * **answer**: Cursor's API has no approvals, so `unsupported`.
//! * **result**: the agent's pushed branch and pull request
//!   ([`result_of`]), which `ah cloud land` lands.
//!
//! Secrets are not written: whether `install` sees API-written secrets is a
//! CENV-M0 probe, so the rendered secret names stay the dashboard's.

pub mod client;
pub mod grok_cli;

use serde_json::{Value, json};

use crate::cloud_service::{
    Account, Answer, Binding, CloudService, Cursor, EnvironmentRef, PendingRequest,
    ServiceCapabilities, ServiceError, ServiceEvent, SessionRef, TaskResult, TaskSpec, UserMessage,
    unsupported,
};
use crate::render::RenderedEnvironment;
use crate::service::ServiceId;
use crate::state::CloudState;

pub use client::{ApiAgent, ApiEnvironment, ApiRun, CursorClient, CursorError, FollowUp};
pub use grok_cli::{GrokCliError, GrokCloudCli};

/// The rendered artifact whose text is the environment's `environmentJson`.
pub const ENVIRONMENT_JSON_PATH: &str = ".cursor/environment.json";
/// The model of every launch (`grok-4.7` for Grok Build); Cursor's
/// configured default when unset.
pub const MODEL_ENV: &str = "AH_CURSOR_MODEL";
/// Who owns an environment apply creates: `personal` (the default) or
/// `team`.
pub const OWNER_ENV: &str = "AH_CURSOR_ENV_OWNER";
/// The `grok` program of the CLI launch route (default `grok`).
pub const GROK_BIN_ENV: &str = "AH_CURSOR_GROK_BIN";
/// The longest agent name Cursor takes.
const MAX_AGENT_NAME: usize = 100;

fn service_error(error: &CursorError) -> ServiceError {
    ServiceError::Service {
        service: ServiceId::Cursor,
        code: error.code().to_owned(),
        message: error.to_string(),
    }
}

/// The fixed state of a run status (`Run.status`). `CANCELLED` stops the
/// run but the agent takes follow-ups, so it is `idle`; `EXPIRED` and
/// `ERROR` end it as `failed`. A status this mapping does not know is
/// `unknown`, never guessed.
pub fn run_state(status: &str) -> CloudState {
    match status {
        "CREATING" | "RUNNING" | "WAITING_FOR_BACKGROUND_WORK" => CloudState::Running,
        "FINISHED" => CloudState::Finished,
        "CANCELLED" => CloudState::Idle,
        "ERROR" | "EXPIRED" => CloudState::Failed,
        _ => CloudState::Unknown,
    }
}

/// The state of an agent whose newest run is `run`: an archived agent is
/// `archived` whatever its run says; an agent without a run is `unknown`.
pub fn agent_state(agent: &ApiAgent, run: Option<&ApiRun>) -> CloudState {
    if agent.status == "ARCHIVED" {
        return CloudState::Archived;
    }
    run.map_or(CloudState::Unknown, |r| run_state(&r.status))
}

/// A repository URL as `git` and `ah cloud land` take it: Cursor answers
/// pushed branches without their scheme (`github.com/org/repo`), which gets
/// `https://`; a URL with a scheme, an absolute path and the scp form are
/// kept.
pub fn repo_fetch_url(repo_url: &str) -> String {
    let repo_url = repo_url.trim();
    if repo_url.contains("://") || repo_url.starts_with('/') || repo_url.contains('@') {
        repo_url.to_owned()
    } else {
        format!("https://{repo_url}")
    }
}

/// The URL of a declared or requested repository: `owner/name` is GitHub's
/// (`https://github.com/owner/name`); a URL or path is kept.
pub fn declared_repo_url(repo: &str) -> String {
    let repo = repo.trim();
    let looks_like_owner_name =
        repo.split('/').count() == 2 && !repo.contains(':') && !repo.starts_with('/');
    if looks_like_owner_name {
        format!("https://github.com/{repo}")
    } else {
        repo.to_owned()
    }
}

/// What a run's `git` shows the agent produced: its first pull request, else
/// its first pushed branch, else nothing.
pub fn result_of(run: &ApiRun) -> TaskResult {
    let branches = run.git.as_ref().map(|g| g.branches.as_slice()).unwrap_or_default();
    if let Some(pr) = branches.iter().find_map(|b| b.pr_url.clone().filter(|u| !u.is_empty())) {
        return TaskResult::PullRequest { url: pr };
    }
    branches
        .iter()
        .find_map(|b| {
            b.branch.clone().filter(|n| !n.is_empty()).map(|branch| TaskResult::Branch {
                repo: Some(repo_fetch_url(&b.repo_url)),
                branch,
            })
        })
        .unwrap_or(TaskResult::None)
}

/// The repository and branches a run's `git` names, for `ah cloud land`:
/// the first branch's repository (as a fetch URL) and every branch pushed to
/// it.
pub fn pushed_branches(run: &ApiRun) -> (Option<String>, Vec<String>) {
    let branches = run.git.as_ref().map(|g| g.branches.as_slice()).unwrap_or_default();
    let Some(first) = branches.first() else {
        return (None, Vec::new());
    };
    let repo = first.repo_url.clone();
    let mut names: Vec<String> = branches
        .iter()
        .filter(|b| b.repo_url == repo)
        .filter_map(|b| b.branch.clone())
        .filter(|b| !b.is_empty())
        .collect();
    names.sort();
    names.dedup();
    (Some(repo_fetch_url(&repo)), names)
}

/// The `environmentJson` of a rendering: the text of its
/// [`ENVIRONMENT_JSON_PATH`] artifact, checked to be a JSON object.
pub fn environment_json(rendered: &RenderedEnvironment) -> Result<String, ServiceError> {
    let refuse = |message: String| ServiceError::Service {
        service: ServiceId::Cursor,
        code: "invalid_declaration".to_owned(),
        message,
    };
    if rendered.service != ServiceId::Cursor {
        return Err(refuse(format!(
            "a {} rendering is not Cursor's",
            rendered.service
        )));
    }
    let artifact = rendered
        .artifacts
        .get(ENVIRONMENT_JSON_PATH)
        .ok_or_else(|| refuse(format!("the rendering has no {ENVIRONMENT_JSON_PATH}")))?;
    match serde_json::from_str::<Value>(&artifact.content) {
        Ok(Value::Object(_)) => Ok(artifact.content.clone()),
        Ok(_) => Err(refuse(format!(
            "{ENVIRONMENT_JSON_PATH} is not a JSON object"
        ))),
        Err(e) => Err(refuse(format!("{ENVIRONMENT_JSON_PATH} is not JSON: {e}"))),
    }
}

/// The poll cursor: `<run id>|<status>` of the last state reported.
fn cursor_text(run: &ApiRun) -> String {
    format!("{}|{}", run.id, run.status)
}

/// A `TaskSpec` repository, `owner/name` or `owner/name@ref`, as Cursor's
/// `RepoConfig`.
fn repo_config(repo: &str) -> Value {
    let repo = repo.trim();
    // Only the `owner/name@ref` shorthand carries a ref; a URL, a path or the
    // scp form (`git@host:…`) is passed whole.
    let shorthand = !repo.contains(':') && !repo.starts_with('/');
    match repo.rsplit_once('@') {
        Some((name, git_ref)) if shorthand && !name.is_empty() && !git_ref.is_empty() => {
            json!({ "url": declared_repo_url(name), "startingRef": git_ref })
        }
        _ => json!({ "url": declared_repo_url(repo) }),
    }
}

fn parse_ms(text: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text?).ok().map(|t| t.timestamp_millis())
}

/// Cursor cloud agents through one account's API key (and, without one,
/// `grok cloud send` for launches).
#[derive(Clone, Debug)]
pub struct CursorService {
    api: Result<CursorClient, CursorError>,
    model: Option<String>,
    owner: String,
    cli: Option<GrokCloudCli>,
}

impl CursorService {
    /// The service over `api` (an error when no key is configured, which
    /// every API call then reports).
    pub fn new(api: Result<CursorClient, CursorError>) -> Self {
        Self {
            api,
            model: None,
            owner: "personal".to_owned(),
            cli: None,
        }
    }

    /// The service of the process environment: [`client::API_KEY_ENV`],
    /// [`client::BASE_URL_ENV`], [`MODEL_ENV`], [`OWNER_ENV`]; and, for a
    /// launch without a key, `grok` ([`GROK_BIN_ENV`]) run in `checkout`.
    pub fn from_lookup(
        get: &dyn Fn(&str) -> Option<String>,
        checkout: Option<std::path::PathBuf>,
    ) -> Self {
        let mut service = Self::new(CursorClient::from_lookup(get));
        service.model = get(MODEL_ENV).map(|m| m.trim().to_owned()).filter(|m| !m.is_empty());
        if let Some(owner) = get(OWNER_ENV).map(|o| o.trim().to_owned()).filter(|o| !o.is_empty()) {
            service.owner = owner;
        }
        service.cli = checkout.map(|checkout| GrokCloudCli {
            program: get(GROK_BIN_ENV)
                .filter(|p| !p.trim().is_empty())
                .unwrap_or_else(|| "grok".to_owned())
                .into(),
            checkout,
        });
        service
    }

    /// The same service launching with `model`.
    #[must_use]
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model;
        self
    }

    /// The same service creating environments owned by `owner`.
    #[must_use]
    pub fn with_owner(mut self, owner: impl Into<String>) -> Self {
        self.owner = owner.into();
        self
    }

    /// The same service launching through `cli` when it has no API key.
    #[must_use]
    pub fn with_cli(mut self, cli: Option<GrokCloudCli>) -> Self {
        self.cli = cli;
        self
    }

    /// The API client, or why there is none.
    pub fn api(&self) -> Result<&CursorClient, ServiceError> {
        self.api.as_ref().map_err(service_error)
    }

    /// The agent and its newest run.
    pub async fn agent_and_run(
        &self,
        agent_id: &str,
    ) -> Result<(ApiAgent, Option<ApiRun>), ServiceError> {
        let api = self.api()?;
        let agent = api.get_agent(agent_id).await.map_err(|e| service_error(&e))?;
        let run = match agent.latest_run_id.as_deref().filter(|r| !r.is_empty()) {
            Some(run_id) => {
                Some(api.get_run(&agent.id, run_id).await.map_err(|e| service_error(&e))?)
            }
            None => api
                .list_runs(&agent.id, 1)
                .await
                .map_err(|e| service_error(&e))?
                .into_iter()
                .next(),
        };
        Ok((agent, run))
    }

    /// The environment named `name` exactly (the listing's `query` matches a
    /// substring).
    async fn find_environment(&self, name: &str) -> Result<Option<ApiEnvironment>, ServiceError> {
        let (items, _) =
            self.api()?.list_environments(Some(name)).await.map_err(|e| service_error(&e))?;
        Ok(items.into_iter().find(|e| e.name.as_deref() == Some(name)))
    }

    /// Writes `environment_json` into environment `id`; `Ok(false)` when it
    /// no longer exists.
    async fn update(&self, id: &str, environment_json: &str) -> Result<bool, ServiceError> {
        match self.api()?.update_environment_json(id, environment_json).await {
            Ok(()) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(service_error(&e)),
        }
    }
}

#[async_trait::async_trait]
impl CloudService for CursorService {
    fn id(&self) -> ServiceId {
        ServiceId::Cursor
    }

    fn capabilities(&self) -> ServiceCapabilities {
        ServiceCapabilities {
            apply_environment: true,
            list_environments: true,
            launch: true,
            follow: true,
            send: true,
            answer: false,
        }
    }

    async fn list_environments(
        &self,
        _acct: &Account,
    ) -> Result<Vec<EnvironmentRef>, ServiceError> {
        let (items, _) =
            self.api()?.list_environments(None).await.map_err(|e| service_error(&e))?;
        Ok(items
            .into_iter()
            .map(|e| EnvironmentRef {
                name: e.name.unwrap_or_default(),
                id: e.id,
            })
            .collect())
    }

    async fn apply_environment(
        &self,
        acct: &Account,
        rendered: &RenderedEnvironment,
        current: Option<&Binding>,
    ) -> Result<Binding, ServiceError> {
        let environment_json = environment_json(rendered)?;
        let api = self.api()?;
        let name = rendered.service_name.as_str();

        // 1. The bound environment, when it still exists.
        let mut id = None;
        if let Some(bound) = current.map(|b| b.environment_id.as_str()).filter(|i| !i.is_empty()) {
            if self.update(bound, &environment_json).await? {
                id = Some(bound.to_owned());
            }
        }
        // 2. An environment of the same name (made in the dashboard, or by
        //    another device), adopted rather than duplicated.
        if id.is_none() {
            if let Some(found) = self.find_environment(name).await? {
                if self.update(&found.id, &environment_json).await? {
                    id = Some(found.id);
                }
            }
        }
        // 3. A new one. A name taken meanwhile answers the existing id.
        let id = match id {
            Some(id) => id,
            None => {
                let repos: Vec<String> =
                    rendered.repos.iter().map(|r| declared_repo_url(r)).collect();
                match api.create_environment(&self.owner, name, &repos, &environment_json).await {
                    Ok(created) => created.id,
                    Err(CursorError::Api {
                        status: 409,
                        environment_id: Some(existing),
                        ..
                    }) => {
                        if !self.update(&existing, &environment_json).await? {
                            return Err(unsupported(
                                ServiceId::Cursor,
                                "apply an environment",
                                format!(
                                    "environment {name:?} is taken by one this key cannot write"
                                ),
                            ));
                        }
                        existing
                    }
                    Err(e) => return Err(service_error(&e)),
                }
            }
        };
        // The build runs `install` (the setup, which restores the bundle), so
        // the next agent starts from its image.
        api.start_build(&id).await.map_err(|e| service_error(&e))?;
        Ok(Binding {
            service: ServiceId::Cursor,
            account: acct.0.clone(),
            environment: rendered.environment.clone(),
            environment_id: id,
            digest: rendered.digest(),
            applied_at_ms: 0,
            allow_unfit: false,
        })
    }

    async fn launch(
        &self,
        acct: &Account,
        env: &Binding,
        task: &TaskSpec,
    ) -> Result<SessionRef, ServiceError> {
        if task.prompt.trim().is_empty() {
            return Err(ServiceError::Service {
                service: ServiceId::Cursor,
                code: "usage".to_owned(),
                message: "the prompt is empty".to_owned(),
            });
        }
        let api = match (&self.api, &self.cli) {
            (Ok(api), _) => api,
            // No key: `grok cloud send` in the checkout.
            (Err(CursorError::LoginMissing), Some(cli)) => {
                let agent_id =
                    cli.send(self.model.as_deref(), &task.prompt).await.map_err(|e| match e {
                        GrokCliError::NoCloudCommand { .. } => {
                            unsupported(ServiceId::Cursor, "launch", e.to_string())
                        }
                        other => ServiceError::Service {
                            service: ServiceId::Cursor,
                            code: other.code().to_owned(),
                            message: other.to_string(),
                        },
                    })?;
                return Ok(SessionRef {
                    service: ServiceId::Cursor,
                    account: acct.0.clone(),
                    session_id: agent_id,
                });
            }
            (Err(e), _) => return Err(service_error(e)),
        };
        let mut body = json!({
            "prompt": { "text": task.prompt },
            "autoCreatePR": true,
        });
        let name: String = task.task_key.trim().chars().take(MAX_AGENT_NAME).collect();
        if !name.is_empty() {
            body["name"] = json!(name);
        }
        if let Some(model) = &self.model {
            body["model"] = json!({ "id": model });
        }
        if env.environment_id.is_empty() {
            // No bound environment: Cursor picks the repository's saved
            // environment, else its `.cursor/environment.json`.
            if task.repos.is_empty() {
                return Err(ServiceError::Service {
                    service: ServiceId::Cursor,
                    code: "usage".to_owned(),
                    message: "a launch without a bound environment needs a repository".to_owned(),
                });
            }
            body["repos"] = Value::Array(task.repos.iter().map(|r| repo_config(r)).collect());
        } else {
            // The bound environment, by name (repos and a named environment
            // are mutually exclusive in `CreateAgentRequest`).
            let found =
                api.get_environment(&env.environment_id).await.map_err(|e| service_error(&e))?;
            let name =
                found.name.filter(|n| !n.is_empty()).ok_or_else(|| ServiceError::Service {
                    service: ServiceId::Cursor,
                    code: "invalid_response".to_owned(),
                    message: format!(
                        "environment {} has no name to launch in",
                        env.environment_id
                    ),
                })?;
            body["env"] = json!({ "type": "cloud", "name": name });
        }
        let (agent, _run) = api.create_agent(&body).await.map_err(|e| service_error(&e))?;
        Ok(SessionRef {
            service: ServiceId::Cursor,
            account: acct.0.clone(),
            session_id: agent.id,
        })
    }

    async fn poll(
        &self,
        s: &SessionRef,
        since: Cursor,
    ) -> Result<(Vec<ServiceEvent>, Cursor), ServiceError> {
        let (agent, run) = self.agent_and_run(&s.session_id).await?;
        let state = agent_state(&agent, run.as_ref());
        let (now, detail, at_ms) = match &run {
            Some(run) => (
                format!("{}|{}", cursor_text(run), agent.status),
                run.status.clone(),
                parse_ms(run.updated_at.as_deref()),
            ),
            None => (
                format!("-|{}", agent.status),
                "no run".to_owned(),
                parse_ms(agent.updated_at.as_deref()),
            ),
        };
        if since.0.as_deref() == Some(now.as_str()) {
            return Ok((Vec::new(), since));
        }
        let detail = if agent.status == "ARCHIVED" {
            format!("ARCHIVED ({detail})")
        } else {
            detail
        };
        Ok((
            vec![ServiceEvent {
                state,
                detail,
                at_ms,
            }],
            Cursor(Some(now)),
        ))
    }

    async fn send(&self, s: &SessionRef, msg: &UserMessage) -> Result<(), ServiceError> {
        let api = self.api()?;
        match api.create_run(&s.session_id, &msg.0, false).await {
            Ok(_) => Ok(()),
            // A run is active: steer it instead (it takes the prompt at its
            // next safe step, or queues it as the next follow-up).
            Err(e) if e.is_api(409, "agent_busy") => api
                .create_run(&s.session_id, &msg.0, true)
                .await
                .map(|_| ())
                .map_err(|e| service_error(&e)),
            Err(e) => Err(service_error(&e)),
        }
    }

    async fn answer(
        &self,
        _s: &SessionRef,
        _req: &PendingRequest,
        _a: Answer,
    ) -> Result<(), ServiceError> {
        Err(unsupported(
            ServiceId::Cursor,
            "answer a request",
            "Cursor's Cloud Agents API has no approvals; answer in the agent's page on cursor.com",
        ))
    }

    async fn result(&self, s: &SessionRef) -> Result<TaskResult, ServiceError> {
        let (_, run) = self.agent_and_run(&s.session_id).await?;
        Ok(run.as_ref().map_or(TaskResult::None, result_of))
    }
}

#[cfg(test)]
mod tests {
    use super::client::{ApiRunBranch, ApiRunGit};
    use super::*;

    fn run(status: &str, branches: Vec<ApiRunBranch>) -> ApiRun {
        ApiRun {
            id: "run-1".to_owned(),
            agent_id: "bc-1".to_owned(),
            status: status.to_owned(),
            git: Some(ApiRunGit { branches }),
            ..ApiRun::default()
        }
    }

    fn branch(repo: &str, name: &str, pr: Option<&str>) -> ApiRunBranch {
        ApiRunBranch {
            repo_url: repo.to_owned(),
            branch: Some(name.to_owned()),
            pr_url: pr.map(str::to_owned),
        }
    }

    #[test]
    fn every_run_status_maps_to_one_fixed_state() {
        let table = [
            ("CREATING", CloudState::Running),
            ("RUNNING", CloudState::Running),
            ("WAITING_FOR_BACKGROUND_WORK", CloudState::Running),
            ("FINISHED", CloudState::Finished),
            ("CANCELLED", CloudState::Idle),
            ("ERROR", CloudState::Failed),
            ("EXPIRED", CloudState::Failed),
            ("SOMETHING_NEW", CloudState::Unknown),
            ("", CloudState::Unknown),
        ];
        for (status, state) in table {
            assert_eq!(run_state(status), state, "{status}");
        }
    }

    #[test]
    fn an_archived_agent_is_archived_and_one_without_a_run_unknown() {
        let mut agent = ApiAgent {
            status: "ACTIVE".to_owned(),
            ..ApiAgent::default()
        };
        assert_eq!(agent_state(&agent, None), CloudState::Unknown);
        assert_eq!(
            agent_state(&agent, Some(&run("RUNNING", vec![]))),
            CloudState::Running
        );
        agent.status = "ARCHIVED".to_owned();
        assert_eq!(
            agent_state(&agent, Some(&run("RUNNING", vec![]))),
            CloudState::Archived
        );
    }

    #[test]
    fn the_result_is_the_pull_request_else_the_branch() {
        assert_eq!(result_of(&run("FINISHED", vec![])), TaskResult::None);
        assert_eq!(
            result_of(&run(
                "FINISHED",
                vec![branch("github.com/o/r", "cursor/x", None)]
            )),
            TaskResult::Branch {
                repo: Some("https://github.com/o/r".to_owned()),
                branch: "cursor/x".to_owned()
            }
        );
        assert_eq!(
            result_of(&run(
                "FINISHED",
                vec![
                    branch("github.com/o/r", "cursor/x", None),
                    branch(
                        "github.com/o/r",
                        "cursor/y",
                        Some("https://github.com/o/r/pull/7")
                    )
                ]
            )),
            TaskResult::PullRequest {
                url: "https://github.com/o/r/pull/7".to_owned()
            }
        );
    }

    #[test]
    fn pushed_branches_are_those_of_the_first_repository() {
        let (repo, names) = pushed_branches(&run(
            "FINISHED",
            vec![
                branch("github.com/o/r", "cursor/b", None),
                branch("github.com/o/other", "cursor/z", None),
                branch("github.com/o/r", "cursor/a", None),
                branch("github.com/o/r", "cursor/a", None),
            ],
        ));
        assert_eq!(repo.as_deref(), Some("https://github.com/o/r"));
        assert_eq!(names, ["cursor/a", "cursor/b"]);
        assert_eq!(pushed_branches(&run("RUNNING", vec![])), (None, vec![]));
    }

    #[test]
    fn repository_urls_are_normalised() {
        assert_eq!(repo_fetch_url("github.com/o/r"), "https://github.com/o/r");
        assert_eq!(
            repo_fetch_url("https://github.com/o/r"),
            "https://github.com/o/r"
        );
        assert_eq!(repo_fetch_url("/srv/git/r.git"), "/srv/git/r.git");
        assert_eq!(
            repo_fetch_url("git@github.com:o/r.git"),
            "git@github.com:o/r.git"
        );
        assert_eq!(declared_repo_url("o/r"), "https://github.com/o/r");
        assert_eq!(
            declared_repo_url("https://gitlab.com/o/r"),
            "https://gitlab.com/o/r"
        );
        assert_eq!(
            repo_config("o/r@main"),
            json!({"url": "https://github.com/o/r", "startingRef": "main"})
        );
        assert_eq!(repo_config("o/r"), json!({"url": "https://github.com/o/r"}));
        assert_eq!(
            repo_config("git@github.com:o/r.git"),
            json!({"url": "git@github.com:o/r.git"})
        );
    }
}
