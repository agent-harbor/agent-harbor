// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Antigravity remote agents as a [`CloudService`] (CENV-M8;
//! `specs/Cloud-Environments.md` § Per-service routes, "Antigravity remote";
//! `specs/3rd-Party-Agents/AntiGravity-Cloud.md`).
//!
//! Every call drives `agy --remote-agent` in a pty: agy has no headless mode
//! for remote agents and no public API.
//!
//! * **apply** writes the environment into the remote project named by the
//!   rendering (`services.antigravity.project`): creates the project when it
//!   does not exist, attaches the declared repositories and replaces its
//!   setup script with the rendered `settings/env-setup.sh`, through agy's
//!   `/projects` form and an `$EDITOR` stand-in. A repository agy does not
//!   list means the `antigravity-for-github` App is not installed on its
//!   owner, and apply says so naming the owner and the install page.
//! * **launch** switches agy to the project, sends the prompt (which names
//!   the branch the VM pushes), and records the conversation.
//! * **poll** opens the conversation and maps the screen to a state; a
//!   conversation whose branch is on the remote and whose turn has ended is
//!   `finished`. **result** is that branch, which `ah cloud land` lands.
//! * **send** adds a message; **answer** is unsupported: remote agents run
//!   "always proceed" and agy offers no approval prompt to answer.
//!
//! agy CLIs of one login share one current project, so every call holds a
//! host-wide lock while its agy runs (`lock`). Every TUI fact is in
//! `screen`; `driver` sequences the keys.

pub mod driver;
pub mod lock;
pub mod pty;
pub mod screen;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use driver::{Agy, AgyConfig, AgyError, GITHUB_BASE, Timeouts};

use crate::cloud_service::{
    Account, Answer, Binding, CloudService, Cursor, EnvironmentRef, PendingRequest,
    ServiceCapabilities, ServiceError, ServiceEvent, SessionRef, TaskResult, TaskSpec, UserMessage,
    unsupported,
};
use crate::render::RenderedEnvironment;
use crate::service::ServiceId;
use crate::state::CloudState;
use screen::FollowScreen;

/// The rendered setup script apply writes.
pub const SETUP_ARTIFACT: &str = "settings/env-setup.sh";

/// The prefix of the branch a launched task pushes.
pub const BRANCH_PREFIX: &str = "ah/antigravity/";

/// The file of launched sessions, in the state directory.
pub const SESSIONS_FILE: &str = "antigravity-sessions.json";

/// What Agent Harbor knows of a launched conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchedConversation {
    /// The account.
    pub account: String,
    /// The remote project.
    pub project: String,
    /// The repository the task pushes to (`owner/name`).
    pub repo: String,
    /// The branch it was told to push.
    pub branch: String,
    /// The batch and task keys.
    pub batch_id: String,
    /// The task key.
    pub task_key: String,
}

#[derive(Default, Serialize, Deserialize)]
struct SessionsFile {
    version: u32,
    sessions: BTreeMap<String, LaunchedConversation>,
}

/// Antigravity's [`CloudService`].
#[derive(Clone, Debug)]
pub struct AntigravityService {
    agy: Arc<Agy>,
}

impl AntigravityService {
    /// The service over `config`.
    pub fn new(config: AgyConfig) -> Self {
        Self {
            agy: Arc::new(Agy::new(config)),
        }
    }

    /// The clone URL of `repo` (`owner/name`) under [`AgyConfig::git_base`]:
    /// the URL [`Agy::branch_pushed`] reads, so a landing fetches the branch
    /// from where it was seen.
    pub fn repo_url(&self, repo: &str) -> String {
        driver::repo_url(&self.agy.config().git_base, repo)
    }

    fn sessions_path(&self) -> PathBuf {
        self.agy.config().state_dir.join(SESSIONS_FILE)
    }

    /// A launched conversation, by id.
    pub fn launched(&self, id: &str) -> Result<Option<LaunchedConversation>, ServiceError> {
        Ok(self.load_sessions()?.sessions.get(id).cloned())
    }

    fn load_sessions(&self) -> Result<SessionsFile, ServiceError> {
        let path = self.sessions_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SessionsFile {
                    version: 1,
                    ..SessionsFile::default()
                });
            }
            Err(e) => return Err(store_error(&path, e)),
        };
        let file: SessionsFile = serde_json::from_str(&text).map_err(|e| store_error(&path, e))?;
        if file.version != 1 {
            return Err(store_error(
                &path,
                format!("unknown version {}", file.version),
            ));
        }
        Ok(file)
    }

    fn record(&self, id: &str, launched: LaunchedConversation) -> Result<(), ServiceError> {
        let path = self.sessions_path();
        let mut file = self.load_sessions()?;
        file.version = 1;
        file.sessions.insert(id.to_string(), launched);
        let text = serde_json::to_string_pretty(&file).map_err(|e| store_error(&path, e))?;
        crate::binding::write_atomically(&path, &(text + "\n")).map_err(|e| store_error(&path, e))
    }

    fn session(&self, s: &SessionRef) -> Result<LaunchedConversation, ServiceError> {
        self.launched(&s.session_id)?.ok_or_else(|| ServiceError::Service {
            service: ServiceId::Antigravity,
            code: "not_found".into(),
            message: format!(
                "conversation {} was not launched from this device (no record in {})",
                s.session_id,
                self.sessions_path().display()
            ),
        })
    }

    /// Run `f` on a blocking thread.
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Agy) -> Result<T, AgyError> + Send + 'static,
    ) -> Result<T, ServiceError> {
        let agy = Arc::clone(&self.agy);
        tokio::task::spawn_blocking(move || f(&agy))
            .await
            .map_err(|e| {
                service_error(&AgyError {
                    code: "agy_failed",
                    message: format!("the agy call panicked or was cancelled: {e}"),
                })
            })?
            .map_err(|e| service_error(&e))
    }
}

fn store_error(path: &std::path::Path, e: impl std::fmt::Display) -> ServiceError {
    ServiceError::Service {
        service: ServiceId::Antigravity,
        code: "registry".into(),
        message: format!("the Antigravity sessions at {}: {e}", path.display()),
    }
}

fn service_error(e: &AgyError) -> ServiceError {
    ServiceError::Service {
        service: ServiceId::Antigravity,
        code: e.code.into(),
        message: e.message.clone(),
    }
}

fn usage(message: impl Into<String>) -> ServiceError {
    ServiceError::Service {
        service: ServiceId::Antigravity,
        code: "usage".into(),
        message: message.into(),
    }
}

/// The branch a task pushes: [`BRANCH_PREFIX`] and its task key (letters,
/// digits, `-`, `_`, `.`; 1 to 100 of them).
pub fn branch_for(task: &TaskSpec) -> Result<String, ServiceError> {
    let key = task.task_key.trim();
    let ok = !key.is_empty()
        && key.len() <= 100
        && !key.starts_with(['.', '-'])
        && !key.ends_with(".lock")
        && !key.contains("..")
        && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        return Err(usage(format!(
            "task key {key:?} cannot name a branch: use 1 to 100 letters, digits, '-', '_' or '.'"
        )));
    }
    Ok(format!("{BRANCH_PREFIX}{key}"))
}

/// The prompt sent: the task's, then where to push.
pub fn prompt_for(task: &TaskSpec, repo: &str, branch: &str) -> String {
    format!(
        "{}\n\nWhen you are done, commit your changes and push them to a new branch named \
         `{branch}` in the repository `{repo}`. Push to no other branch.",
        task.prompt.trim_end()
    )
}

fn is_repo_slug(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let ok = |p: Option<&str>| {
        p.is_some_and(|p| {
            !p.is_empty()
                && !p.starts_with('.')
                && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    };
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

/// The state of a followed conversation, from the screen and whether its
/// branch is on the remote (CENV-AREQ4: what cannot be read is `unknown`).
pub fn derive_state(screen: &FollowScreen, branch_pushed: bool) -> CloudState {
    match screen {
        FollowScreen::SignIn | FollowScreen::Unrecognized => CloudState::Unknown,
        FollowScreen::EnvironmentTimeExhausted => CloudState::WaitingLimit,
        FollowScreen::GithubConnection(_) => CloudState::WaitingGithub,
        FollowScreen::Running => CloudState::Running,
        FollowScreen::Idle if branch_pushed => CloudState::Finished,
        FollowScreen::Idle => CloudState::Idle,
    }
}

#[async_trait::async_trait]
impl CloudService for AntigravityService {
    fn id(&self) -> ServiceId {
        ServiceId::Antigravity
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
            ServiceId::Antigravity,
            "list environments",
            "agy shows remote projects only in its /projects view; apply names the project",
        ))
    }

    async fn apply_environment(
        &self,
        acct: &Account,
        rendered: &RenderedEnvironment,
        _current: Option<&Binding>,
    ) -> Result<Binding, ServiceError> {
        let script = rendered
            .artifacts
            .get(SETUP_ARTIFACT)
            .map(|a| a.content.clone())
            .ok_or_else(|| usage(format!("the rendering has no {SETUP_ARTIFACT}")))?;
        let project = rendered.service_name.clone();
        let repos = rendered.repos.clone();
        let written = {
            let project = project.clone();
            self.blocking(move |agy| agy.apply_project(&project, &repos, &script)).await?
        };
        Ok(Binding {
            service: ServiceId::Antigravity,
            account: acct.0.clone(),
            environment: rendered.environment.clone(),
            environment_id: written.project,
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
            return Err(usage("the prompt is empty"));
        }
        let repo = task
            .repos
            .first()
            .cloned()
            .ok_or_else(|| usage("name the repository the task pushes to (owner/name)"))?;
        if !is_repo_slug(&repo) {
            return Err(usage(format!("{repo:?} is not an owner/name repository")));
        }
        let branch = branch_for(task)?;
        let project = env.environment_id.clone();
        let prompt = prompt_for(task, &repo, &branch);
        let id = {
            let project = project.clone();
            self.blocking(move |agy| agy.launch(&project, &prompt)).await?
        };
        self.record(
            &id,
            LaunchedConversation {
                account: acct.0.clone(),
                project,
                repo,
                branch,
                batch_id: task.batch_id.clone(),
                task_key: task.task_key.clone(),
            },
        )?;
        Ok(SessionRef {
            service: ServiceId::Antigravity,
            account: acct.0.clone(),
            session_id: id,
        })
    }

    async fn poll(
        &self,
        s: &SessionRef,
        since: Cursor,
    ) -> Result<(Vec<ServiceEvent>, Cursor), ServiceError> {
        let launched = self.session(s)?;
        let id = s.session_id.clone();
        let followed = self.blocking(move |agy| agy.follow(&id)).await;
        let (state, detail) = match followed {
            Ok(f) => {
                let pushed = if matches!(f.screen, FollowScreen::Idle | FollowScreen::Running) {
                    let (repo, branch) = (launched.repo.clone(), launched.branch.clone());
                    self.blocking(move |agy| agy.branch_pushed(&repo, &branch)).await?
                } else {
                    None
                };
                let state = derive_state(&f.screen, pushed.is_some());
                let detail = match (&f.screen, &pushed) {
                    (FollowScreen::GithubConnection(org), _) => format!(
                        "agy asks to connect GitHub{}: install the {} App there and sign in",
                        if org.is_empty() {
                            String::new()
                        } else {
                            format!(" for {org}")
                        },
                        screen::GITHUB_APP
                    ),
                    (_, Some(commit)) => format!("branch {} at {commit}", launched.branch),
                    _ => f.tail,
                };
                (state, detail)
            }
            // A start that stops on a blocking prompt is a state of the
            // conversation, except a missing sign-in, which is the device's.
            Err(e) if e.code() == "environment_time_exhausted" => {
                (CloudState::WaitingLimit, e.to_string())
            }
            Err(e) if e.code() == "github_app_missing" => {
                (CloudState::WaitingGithub, e.to_string())
            }
            Err(e) => return Err(e),
        };
        let key = format!("{state}|{detail}");
        if since.0.as_deref() == Some(key.as_str()) {
            return Ok((Vec::new(), since));
        }
        Ok((
            vec![ServiceEvent {
                state,
                detail,
                at_ms: None,
            }],
            Cursor(Some(key)),
        ))
    }

    async fn send(&self, s: &SessionRef, msg: &UserMessage) -> Result<(), ServiceError> {
        self.session(s)?;
        if msg.0.trim().is_empty() {
            return Err(usage("the message is empty"));
        }
        let (id, text) = (s.session_id.clone(), msg.0.clone());
        self.blocking(move |agy| agy.send(&id, &text)).await
    }

    async fn answer(
        &self,
        _s: &SessionRef,
        _req: &PendingRequest,
        _a: Answer,
    ) -> Result<(), ServiceError> {
        Err(unsupported(
            ServiceId::Antigravity,
            "answer a request",
            "remote agents run with 'always proceed' and agy shows no approval to answer; \
             change permissions in the Antigravity app",
        ))
    }

    async fn result(&self, s: &SessionRef) -> Result<TaskResult, ServiceError> {
        let launched = self.session(s)?;
        let (repo, branch) = (launched.repo.clone(), launched.branch.clone());
        let pushed = self.blocking(move |agy| agy.branch_pushed(&repo, &branch)).await?;
        Ok(match pushed {
            Some(_) => TaskResult::Branch {
                repo: Some(launched.repo),
                branch: launched.branch,
            },
            None => TaskResult::None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(key: &str) -> TaskSpec {
        TaskSpec {
            prompt: "Fix the parser.\n".into(),
            repos: vec!["agent-harbor/nim-libvterm".into()],
            batch_id: "b1".into(),
            task_key: key.into(),
        }
    }

    #[test]
    fn the_branch_comes_from_the_task_key() {
        assert_eq!(
            branch_for(&task("sgr-16")).unwrap(),
            "ah/antigravity/sgr-16"
        );
        for bad in [
            "",
            "a b",
            "..x",
            "x..y",
            "-x",
            "a/b",
            "x.lock",
            &"k".repeat(101),
        ] {
            assert!(branch_for(&task(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_prompt_names_the_branch_and_the_repository() {
        let p = prompt_for(
            &task("k1"),
            "agent-harbor/nim-libvterm",
            "ah/antigravity/k1",
        );
        assert!(p.starts_with("Fix the parser.\n\n"), "{p}");
        assert!(
            p.contains("`ah/antigravity/k1`") && p.contains("`agent-harbor/nim-libvterm`"),
            "{p}"
        );
    }

    #[test]
    fn states_map_from_the_screen_and_the_branch() {
        use CloudState as S;
        assert_eq!(derive_state(&FollowScreen::Running, true), S::Running);
        assert_eq!(derive_state(&FollowScreen::Idle, true), S::Finished);
        assert_eq!(derive_state(&FollowScreen::Idle, false), S::Idle);
        assert_eq!(
            derive_state(&FollowScreen::EnvironmentTimeExhausted, false),
            S::WaitingLimit
        );
        assert_eq!(
            derive_state(&FollowScreen::GithubConnection("o".into()), false),
            S::WaitingGithub
        );
        assert_eq!(derive_state(&FollowScreen::Unrecognized, true), S::Unknown);
    }

    #[test]
    fn repositories_are_owner_slash_name() {
        assert!(is_repo_slug("agent-harbor/GuiAssert"));
        for bad in ["x", "a/b/c", "/b", "a/", "a/.git", "a/b c"] {
            assert!(!is_repo_slug(bad), "{bad}");
        }
    }
}
