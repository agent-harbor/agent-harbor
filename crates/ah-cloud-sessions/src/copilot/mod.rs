// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub Copilot cloud agent as a [`CloudService`] (milestone CENV-M6;
//! `specs/Cloud-Environments.md` § The Copilot cloud agent route).
//!
//! A Copilot environment is a repository: its committed
//! `.github/workflows/copilot-setup-steps.yml`, its Agents secrets and the
//! repository variable that extends the agent's firewall. A task is an
//! agent session started with `gh agent-task create`, followed with `gh
//! agent-task view`, and its result is the draft pull request the agent
//! opens, landed by CLD-AREQ9's lander from the pull request's head branch.
//!
//! Every call goes through a [`GhRunner`] ([`gh`]), so the service is
//! tested against a scripted runner and against a mock `gh` on `PATH`.
//! Secret values come from a [`SecretSource`] and reach `gh` only on its
//! standard input; no message, log line or binding ever holds one.
//!
//! References: `gh agent-task` (gh 2.80+, preview,
//! <https://cli.github.com/manual/gh_agent-task>), the contents API
//! (<https://docs.github.com/en/rest/repos/contents#create-or-update-file-contents>),
//! Agents secrets (`gh secret set --app agents`,
//! <https://cli.github.com/manual/gh_secret_set>), the firewall variable
//! (<https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent/customize-the-agent-firewall>).

pub mod gh;

use std::fmt;

use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;

use self::gh::{GhOperation, GhOutput, GhRunner, classify, not_started, sanitize};
use crate::cloud_service::{
    Account, Answer, Binding, CloudService, Cursor, EnvironmentRef, PendingRequest,
    ServiceCapabilities, ServiceError, ServiceEvent, SessionRef, TaskResult, TaskSpec, UserMessage,
    unsupported,
};
use crate::render::{Destination, RenderedEnvironment};
use crate::service::ServiceId;
use crate::state::CloudState;

/// The repository variable that adds hosts to the agent's firewall.
pub const FIREWALL_VARIABLE: &str = "COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS";

/// The prefix of the environment variable a secret's value is read from by
/// [`EnvSecretSource`]: `AH_CLOUD_SECRET_<NAME>`.
pub const SECRET_ENV_PREFIX: &str = "AH_CLOUD_SECRET_";

/// The JSON fields `gh agent-task view` is asked for.
const TASK_FIELDS: &str = "id,name,state,repository,pullRequestNumber,pullRequestUrl,\
                           pullRequestState,createdAt,updatedAt,completedAt";

/// A secret's value. Its `Debug` and `Display` never show it.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wrap `value`.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value, for the one place that hands it to `gh`.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue([secret])")
    }
}

/// Where the values of the rendering's secrets come from (the operator's
/// credential store; spec § The Copilot cloud agent route).
pub trait SecretSource: Send + Sync {
    /// The value of secret `name`, `Ok(None)` when the source has none.
    fn value(&self, name: &str) -> Result<Option<SecretValue>, ServiceError>;

    /// Where the source looks for `name`, for the refusal of a missing one
    /// (never the value).
    fn describe(&self, name: &str) -> String;
}

/// Secrets from this process's environment: `AH_CLOUD_SECRET_<NAME>`.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvSecretSource;

impl SecretSource for EnvSecretSource {
    fn value(&self, name: &str) -> Result<Option<SecretValue>, ServiceError> {
        Ok(std::env::var(format!("{SECRET_ENV_PREFIX}{name}"))
            .ok()
            .filter(|v| !v.is_empty())
            .map(SecretValue::new))
    }

    fn describe(&self, name: &str) -> String {
        format!("the environment variable {SECRET_ENV_PREFIX}{name}")
    }
}

/// An agent task as `gh agent-task view --json` answers it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTask {
    /// The session id.
    #[serde(default)]
    pub id: String,
    /// The task's name (its first prompt line).
    #[serde(default)]
    pub name: Option<String>,
    /// The session state (`queued`, `in_progress`, `completed`, …).
    #[serde(default)]
    pub state: String,
    /// The repository, `owner/name` (or an object naming it).
    #[serde(default, deserialize_with = "repository_name")]
    pub repository: Option<String>,
    /// The pull request's number.
    #[serde(default)]
    pub pull_request_number: Option<u64>,
    /// The pull request's URL.
    #[serde(default)]
    pub pull_request_url: Option<String>,
    /// The pull request's state (`OPEN`, `MERGED`, `CLOSED`).
    #[serde(default)]
    pub pull_request_state: Option<String>,
    /// When it was created (RFC 3339).
    #[serde(default)]
    pub created_at: Option<String>,
    /// When it last changed (RFC 3339): the poll cursor.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// When it completed (RFC 3339).
    #[serde(default)]
    pub completed_at: Option<String>,
}

/// `repository` is `owner/name`, or an object with `nameWithOwner` (or
/// `owner.login` and `name`), depending on the gh version.
fn repository_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match value {
        Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s),
        Some(serde_json::Value::Object(map)) => map
            .get("nameWithOwner")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| {
                let owner = map.get("owner")?.get("login")?.as_str()?;
                let name = map.get("name")?.as_str()?;
                Some(format!("{owner}/{name}"))
            }),
        _ => None,
    })
}

/// The CLD-AREQ2 state of a Copilot agent session's `state` (spec § The
/// Copilot cloud agent route, "follow"). A state not listed is `unknown`,
/// never guessed.
pub fn map_state(state: &str) -> CloudState {
    match state.trim().to_ascii_lowercase().as_str() {
        "queued" | "in_progress" => CloudState::Running,
        "completed" => CloudState::Finished,
        "idle" | "waiting_for_user" => CloudState::Idle,
        "failed" | "timed_out" | "cancelled" => CloudState::Failed,
        _ => CloudState::Unknown,
    }
}

/// What `gh agent-task create` printed, read: the session id and, when it
/// names one, the pull request URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedTask {
    /// The agent session's id.
    pub session_id: String,
    /// `https://github.com/<o>/<r>/pull/<n>`, when printed.
    pub pull_request_url: Option<String>,
}

/// Whether `word` is a UUID in its canonical 8-4-4-4-12 hex form.
fn is_uuid(word: &str) -> bool {
    let groups: Vec<&str> = word.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Read `gh agent-task create`'s output: the
/// `https://github.com/<o>/<r>/pull/<n>/agent-sessions/<id>` URL it prints
/// (`gh`'s own format), else the first UUID in it. `None` when neither is
/// there.
pub fn parse_created(stdout: &str) -> Option<CreatedTask> {
    let words = stdout.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'));
    let mut first_uuid = None;
    for word in words {
        let word = word.trim_end_matches(['.', ',', ')', ';']);
        if let Some((pr, id)) = word.split_once("/agent-sessions/") {
            let id = id.trim_end_matches('/');
            if is_uuid(id) && pr.contains("/pull/") && pr.starts_with("https://") {
                return Some(CreatedTask {
                    session_id: id.to_ascii_lowercase(),
                    pull_request_url: Some(pr.to_string()),
                });
            }
        }
        if first_uuid.is_none() {
            first_uuid = word.rsplit('/').find(|part| is_uuid(part)).map(str::to_ascii_lowercase);
        }
    }
    first_uuid.map(|session_id| CreatedTask {
        session_id,
        pull_request_url: None,
    })
}

/// `owner/name` of `repo` given as `owner/name` or a GitHub URL
/// (`https://github.com/o/r(.git)`, `git@github.com:o/r.git`). `None` for
/// anything else.
pub fn repo_slug(repo: &str) -> Option<String> {
    let repo = repo.trim();
    let path = if let Some(rest) = repo.strip_prefix("https://github.com/") {
        rest
    } else if let Some(rest) = repo.strip_prefix("git@github.com:") {
        rest
    } else if let Some(rest) = repo.strip_prefix("ssh://git@github.com/") {
        rest
    } else {
        repo
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && !s.starts_with('.')
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (ok(owner) && ok(name)).then(|| format!("{owner}/{name}"))
}

/// The head of a task's pull request: what `ah cloud land` lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestHead {
    /// The pull request's URL.
    pub url: String,
    /// Its number.
    pub number: u64,
    /// Its state (`OPEN`, `MERGED`, `CLOSED`).
    pub state: String,
    /// Whether it is a draft.
    pub is_draft: bool,
    /// The head branch.
    pub branch: String,
    /// The head repository, `owner/name`.
    pub repo: String,
    /// The head repository's clone URL (what `gh repo view --json url`
    /// answers).
    pub repo_url: String,
}

/// GitHub Copilot cloud agent through `gh`.
pub struct CopilotService {
    gh: Box<dyn GhRunner>,
    secrets: Box<dyn SecretSource>,
}

impl CopilotService {
    /// The service over `gh`, reading secret values from `secrets`.
    pub fn new(gh: Box<dyn GhRunner>, secrets: Box<dyn SecretSource>) -> Self {
        Self { gh, secrets }
    }

    /// Run `gh <args>`; a `gh` that cannot start is an error, a failed one
    /// is returned for the caller to classify.
    async fn call(
        &self,
        what: &str,
        args: &[&str],
        stdin: Option<Vec<u8>>,
    ) -> Result<GhOutput, ServiceError> {
        let args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
        self.gh.run(&args, stdin).await.map_err(|e| not_started(what, &e))
    }

    /// Run `gh <args>` and require success.
    async fn call_ok(
        &self,
        operation: GhOperation,
        what: &str,
        args: &[&str],
        stdin: Option<Vec<u8>>,
    ) -> Result<GhOutput, ServiceError> {
        let output = self.call(what, args, stdin).await?;
        if output.success() {
            Ok(output)
        } else {
            Err(classify(operation, what, &output, &[]))
        }
    }

    /// Read every secret the rendering names, refusing a missing one before
    /// anything is written.
    fn secret_values(
        &self,
        rendered: &RenderedEnvironment,
    ) -> Result<Vec<(String, SecretValue)>, ServiceError> {
        let mut values = Vec::new();
        for name in &rendered.secret_names {
            match self.secrets.value(name)? {
                Some(value) => values.push((name.clone(), value)),
                None => {
                    return Err(ServiceError::Service {
                        service: ServiceId::Copilot,
                        code: "secret_missing".to_string(),
                        message: format!(
                            "the environment {} needs the secret {name}, and {} is not set; \
                             nothing was written",
                            rendered.environment,
                            self.secrets.describe(name)
                        ),
                    });
                }
            }
        }
        Ok(values)
    }

    /// Write `value` as the Agents secret `name` of `repo`, the value on
    /// standard input.
    async fn write_secret(
        &self,
        repo: &str,
        name: &str,
        value: &SecretValue,
    ) -> Result<(), ServiceError> {
        let what = format!("writing the Agents secret {name} of {repo}");
        let output = self
            .call(
                &what,
                &["secret", "set", name, "--app", "agents", "--repo", repo],
                Some(value.expose().as_bytes().to_vec()),
            )
            .await?;
        if output.success() {
            Ok(())
        } else {
            Err(classify(
                GhOperation::Apply,
                &what,
                &output,
                &[value.expose()],
            ))
        }
    }

    /// Set the firewall variable to `hosts`, or delete it when `None`.
    async fn write_firewall(&self, repo: &str, hosts: Option<&str>) -> Result<(), ServiceError> {
        match hosts {
            Some(hosts) => {
                let what = format!("setting the variable {FIREWALL_VARIABLE} of {repo}");
                self.call_ok(
                    GhOperation::Apply,
                    &what,
                    &[
                        "variable",
                        "set",
                        FIREWALL_VARIABLE,
                        "--repo",
                        repo,
                        "--body",
                        hosts,
                    ],
                    None,
                )
                .await
                .map(drop)
            }
            None => {
                let what = format!("deleting the variable {FIREWALL_VARIABLE} of {repo}");
                let output = self
                    .call(
                        &what,
                        &["variable", "delete", FIREWALL_VARIABLE, "--repo", repo],
                        None,
                    )
                    .await?;
                if output.success() {
                    return Ok(());
                }
                match classify(GhOperation::Apply, &what, &output, &[]) {
                    // Already absent: what was wanted.
                    e if e.code() == "not_found" => Ok(()),
                    e => Err(e),
                }
            }
        }
    }

    /// Commit `content` at `path` of `repo`'s default branch through the
    /// contents API, unless the file already holds it. Answers whether a
    /// commit was made.
    async fn commit_file(
        &self,
        repo: &str,
        path: &str,
        content: &str,
        message: &str,
    ) -> Result<bool, ServiceError> {
        let endpoint = format!("repos/{repo}/contents/{path}");
        let what = format!("reading {path} of {repo}");
        let output = self.call(&what, &["api", &endpoint], None).await?;
        let current_sha = if output.success() {
            let file: ContentsFile = serde_json::from_str(&output.stdout).map_err(|e| {
                service_error("gh_failed", format!("{what}: unexpected answer: {e}"))
            })?;
            if file.decoded().as_deref() == Some(content) {
                return Ok(false);
            }
            Some(file.sha)
        } else {
            let error = classify(GhOperation::Read, &what, &output, &[]);
            if error.code() != "not_found" {
                return Err(error);
            }
            None
        };
        let mut body = json!({
            "message": message,
            "content": base64::engine::general_purpose::STANDARD.encode(content),
        });
        if let Some(sha) = current_sha {
            body["sha"] = json!(sha);
        }
        let what = format!("committing {path} to {repo}");
        let body =
            serde_json::to_vec(&body).map_err(|e| service_error("gh_failed", e.to_string()))?;
        self.call_ok(
            GhOperation::Apply,
            &what,
            &["api", "--method", "PUT", &endpoint, "--input", "-"],
            Some(body),
        )
        .await?;
        Ok(true)
    }

    /// `gh agent-task view <id>`.
    pub async fn view(&self, session_id: &str) -> Result<AgentTask, ServiceError> {
        check_session_id(session_id)?;
        let what = format!("reading Copilot task {session_id}");
        let output = self
            .call_ok(
                GhOperation::Read,
                &what,
                &["agent-task", "view", session_id, "--json", TASK_FIELDS],
                None,
            )
            .await?;
        serde_json::from_str(&output.stdout)
            .map_err(|e| service_error("gh_failed", format!("{what}: unexpected answer: {e}")))
    }

    /// The head of the task's pull request (`gh pr view`, `gh repo view`).
    pub async fn pull_request(&self, url: &str) -> Result<PullRequestHead, ServiceError> {
        if !url.starts_with("https://") || url.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(service_error(
                "gh_failed",
                format!("{url:?} is not a pull request URL"),
            ));
        }
        let what = format!("reading pull request {url}");
        let output = self
            .call_ok(
                GhOperation::Read,
                &what,
                &[
                    "pr",
                    "view",
                    url,
                    "--json",
                    "number,url,state,isDraft,headRefName,headRepository,headRepositoryOwner",
                ],
                None,
            )
            .await?;
        let pr: PrView = serde_json::from_str(&output.stdout)
            .map_err(|e| service_error("gh_failed", format!("{what}: unexpected answer: {e}")))?;
        let repo = format!(
            "{}/{}",
            pr.head_repository_owner.login, pr.head_repository.name
        );
        let repo = repo_slug(&repo).ok_or_else(|| {
            service_error(
                "gh_failed",
                format!("{what}: the head repository {repo:?} is not owner/name"),
            )
        })?;
        let what = format!("reading repository {repo}");
        let output = self
            .call_ok(
                GhOperation::Read,
                &what,
                &["repo", "view", &repo, "--json", "url"],
                None,
            )
            .await?;
        let view: RepoView = serde_json::from_str(&output.stdout)
            .map_err(|e| service_error("gh_failed", format!("{what}: unexpected answer: {e}")))?;
        Ok(PullRequestHead {
            url: pr.url,
            number: pr.number,
            state: pr.state,
            is_draft: pr.is_draft,
            branch: pr.head_ref_name,
            repo,
            repo_url: view.url,
        })
    }
}

/// A file as the contents API answers it.
#[derive(Deserialize)]
struct ContentsFile {
    sha: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    encoding: String,
}

impl ContentsFile {
    /// The file's text, when the answer carries it in base64.
    fn decoded(&self) -> Option<String> {
        if self.encoding != "base64" {
            return None;
        }
        let compact: String = self.content.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD.decode(compact).ok()?;
        String::from_utf8(bytes).ok()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrView {
    number: u64,
    url: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    is_draft: bool,
    head_ref_name: String,
    head_repository: Named,
    head_repository_owner: Login,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
struct RepoView {
    url: String,
}

fn service_error(code: &str, message: String) -> ServiceError {
    ServiceError::Service {
        service: ServiceId::Copilot,
        code: code.to_string(),
        message,
    }
}

/// A session id `gh` is given must be one word that cannot be read as an
/// option.
fn check_session_id(id: &str) -> Result<(), ServiceError> {
    if ah_domain_types::cloud_session::is_service_session_id(id) && !id.starts_with('-') {
        Ok(())
    } else {
        Err(service_error(
            "invalid_session_id",
            format!("{id:?} is not a Copilot session id"),
        ))
    }
}

/// The repository a Copilot binding names.
fn binding_repo(binding: &Binding) -> Result<String, ServiceError> {
    repo_slug(&binding.environment_id).ok_or_else(|| {
        service_error(
            "invalid_declaration",
            format!(
                "the Copilot environment {} names {:?}, not an owner/name repository",
                binding.environment, binding.environment_id
            ),
        )
    })
}

#[async_trait::async_trait]
impl CloudService for CopilotService {
    fn id(&self) -> ServiceId {
        ServiceId::Copilot
    }

    fn capabilities(&self) -> ServiceCapabilities {
        ServiceCapabilities {
            apply_environment: true,
            list_environments: false,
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
        Err(unsupported(
            ServiceId::Copilot,
            "list environments",
            "a Copilot environment is a repository's committed copilot-setup-steps.yml; \
             `ah cloud env status` reports the bindings",
        ))
    }

    async fn apply_environment(
        &self,
        acct: &Account,
        rendered: &RenderedEnvironment,
        _current: Option<&Binding>,
    ) -> Result<Binding, ServiceError> {
        let repo = repo_slug(&rendered.service_name).ok_or_else(|| {
            service_error(
                "invalid_declaration",
                format!(
                    "services.copilot.repo of {} is {:?}, not owner/name",
                    rendered.environment, rendered.service_name
                ),
            )
        })?;
        // Every value first: a missing one writes nothing.
        let secrets = self.secret_values(rendered)?;
        for (name, value) in &secrets {
            self.write_secret(&repo, name, value).await?;
        }
        let firewall = rendered
            .artifacts
            .get(&format!("settings/{FIREWALL_VARIABLE}"))
            .map(|a| a.content.trim().to_string());
        self.write_firewall(&repo, firewall.as_deref()).await?;
        let digest = rendered.digest();
        let short = digest.trim_start_matches("sha256:").get(..12).unwrap_or_default();
        let message = format!(
            "chore(copilot): apply cloud environment {} ({short})",
            rendered.environment
        );
        for (path, artifact) in &rendered.artifacts {
            if artifact.destination == Destination::Commit {
                self.commit_file(&repo, path, &artifact.content, &message).await?;
            }
        }
        Ok(Binding {
            service: ServiceId::Copilot,
            account: acct.0.clone(),
            environment: rendered.environment.clone(),
            environment_id: repo,
            digest,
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
        // `owner/name` or `owner/name@<branch>` (the revision a task starts
        // from, as `TaskSpec::repos` carries it).
        let (repo, base) = match task.repos.as_slice() {
            [] => (binding_repo(env)?, None),
            // The whole value first: an SSH URL (`git@github.com:o/r`)
            // holds an `@` of its own.
            [one] => match repo_slug(one) {
                Some(slug) => (slug, None),
                None => one
                    .rsplit_once('@')
                    .and_then(|(name, base)| Some((repo_slug(name)?, Some(base))))
                    .ok_or_else(|| {
                        service_error(
                            "usage",
                            format!("{one:?} is not an owner/name GitHub repository"),
                        )
                    })?,
            },
            _ => {
                return Err(service_error(
                    "usage",
                    "a Copilot task has one repository; give one --repo".to_string(),
                ));
            }
        };
        if task.prompt.trim().is_empty() {
            return Err(service_error("usage", "the prompt is empty".to_string()));
        }
        let what = format!("gh agent-task create in {repo}");
        let mut args = vec!["agent-task", "create", "-F", "-", "--repo", repo.as_str()];
        if let Some(base) = base {
            if base.is_empty() || base.starts_with('-') || base.chars().any(char::is_whitespace) {
                return Err(service_error(
                    "usage",
                    format!("{base:?} is not a branch name"),
                ));
            }
            args.extend(["--base", base]);
        }
        let output = self
            .call_ok(
                GhOperation::Launch,
                &what,
                &args,
                Some(task.prompt.as_bytes().to_vec()),
            )
            .await?;
        let created = parse_created(&output.stdout)
            .or_else(|| parse_created(&output.stderr))
            .ok_or_else(|| {
                service_error(
                    "launch_refused",
                    format!(
                        "{what}: gh printed no agent session ({})",
                        sanitize(output.stdout.trim(), &[])
                    ),
                )
            })?;
        Ok(SessionRef {
            service: ServiceId::Copilot,
            account: acct.0.clone(),
            session_id: created.session_id,
        })
    }

    async fn poll(
        &self,
        s: &SessionRef,
        since: Cursor,
    ) -> Result<(Vec<ServiceEvent>, Cursor), ServiceError> {
        let task = self.view(&s.session_id).await?;
        let cursor = Cursor(task.updated_at.clone().or_else(|| Some(task.state.clone())));
        if since.0.is_some() && since == cursor {
            return Ok((Vec::new(), cursor));
        }
        let mut detail = task.state.clone();
        if let Some(pr) = &task.pull_request_state {
            detail.push_str(&format!(", pull request {}", pr.to_ascii_lowercase()));
        }
        let at_ms = task
            .updated_at
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp_millis());
        Ok((
            vec![ServiceEvent {
                state: map_state(&task.state),
                detail,
                at_ms,
            }],
            cursor,
        ))
    }

    async fn send(&self, s: &SessionRef, msg: &UserMessage) -> Result<(), ServiceError> {
        let task = self.view(&s.session_id).await?;
        let Some(url) = task.pull_request_url else {
            return Err(unsupported(
                ServiceId::Copilot,
                "send a message",
                "the task has no pull request yet; Copilot reads messages as @copilot comments on it",
            ));
        };
        let what = format!("commenting on {url}");
        let body = format!("@copilot {}", msg.0);
        self.call_ok(
            GhOperation::Send,
            &what,
            &["pr", "comment", &url, "--body-file", "-"],
            Some(body.into_bytes()),
        )
        .await
        .map(drop)
    }

    async fn answer(
        &self,
        _s: &SessionRef,
        _req: &PendingRequest,
        _a: Answer,
    ) -> Result<(), ServiceError> {
        Err(unsupported(
            ServiceId::Copilot,
            "answer a request",
            "the Copilot cloud agent asks for no approvals; review its pull request",
        ))
    }

    async fn result(&self, s: &SessionRef) -> Result<TaskResult, ServiceError> {
        let task = self.view(&s.session_id).await?;
        Ok(match task.pull_request_url {
            Some(url) if !url.is_empty() => TaskResult::PullRequest { url },
            _ => TaskResult::None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_map_and_an_unknown_one_is_unknown() {
        for (word, state) in [
            ("queued", CloudState::Running),
            ("in_progress", CloudState::Running),
            ("completed", CloudState::Finished),
            ("idle", CloudState::Idle),
            ("waiting_for_user", CloudState::Idle),
            ("failed", CloudState::Failed),
            ("timed_out", CloudState::Failed),
            ("cancelled", CloudState::Failed),
            ("COMPLETED", CloudState::Finished),
            ("brand_new_state", CloudState::Unknown),
            ("", CloudState::Unknown),
        ] {
            assert_eq!(map_state(word), state, "{word}");
        }
    }

    #[test]
    fn the_session_url_gh_prints_is_read() {
        let id = "e2fa49d2-f164-4a56-ab99-498090b8fcdf";
        let created = parse_created(&format!(
            "https://github.com/o/r/pull/12/agent-sessions/{id}\n"
        ))
        .unwrap();
        assert_eq!(created.session_id, id);
        assert_eq!(
            created.pull_request_url.as_deref(),
            Some("https://github.com/o/r/pull/12")
        );
        let queued = parse_created(&format!(
            "job {} queued. View progress: https://github.com/copilot/agents",
            id.to_uppercase()
        ))
        .unwrap();
        assert_eq!(queued.session_id, id);
        assert_eq!(queued.pull_request_url, None);
        assert_eq!(parse_created("created something\n"), None);
        assert_eq!(
            parse_created("https://github.com/o/r/pull/1/agent-sessions/not-a-uuid"),
            None
        );
    }

    #[test]
    fn repositories_are_read_as_owner_name() {
        assert_eq!(repo_slug("o/r").as_deref(), Some("o/r"));
        assert_eq!(
            repo_slug("https://github.com/o/r.git").as_deref(),
            Some("o/r")
        );
        assert_eq!(repo_slug("git@github.com:o/r.git").as_deref(), Some("o/r"));
        assert_eq!(repo_slug("https://example.com/o/r"), None);
        assert_eq!(repo_slug("o/r/x"), None);
        assert_eq!(repo_slug("-o/r"), None);
        assert_eq!(repo_slug("o"), None);
    }

    #[test]
    fn a_secret_value_never_prints() {
        let v = SecretValue::new("hunter2-very-secret");
        assert!(!format!("{v:?}").contains("hunter2"));
    }

    #[test]
    fn the_task_repository_takes_either_spelling() {
        let a: AgentTask =
            serde_json::from_str(r#"{"id":"x","state":"queued","repository":"o/r"}"#).unwrap();
        assert_eq!(a.repository.as_deref(), Some("o/r"));
        let b: AgentTask = serde_json::from_str(
            r#"{"id":"x","state":"queued","repository":{"name":"r","owner":{"login":"o"}}}"#,
        )
        .unwrap();
        assert_eq!(b.repository.as_deref(), Some("o/r"));
    }
}
