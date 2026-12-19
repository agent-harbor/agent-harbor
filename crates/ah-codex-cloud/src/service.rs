// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex Cloud as a [`CloudService`] (`specs/Cloud-Environments.md` § The
//! `CloudService` trait and the registry; milestone CENV-M7).
//!
//! * **Environments** go through the environment-config API of CODEX-M1
//!   ([`EnvironmentClient`]): the first apply creates and publishes the
//!   rendered configuration (or adopts the one configuration of that name
//!   when the binding was lost), a later one updates and republishes it. The
//!   rendered repositories are `owner/name` slugs, resolved to
//!   `github-<id>` at their default branch ([`RepoResolver`]).
//! * **Launch** and **send** run the Codex CLI ([`ExecLauncher`]): `codex
//!   exec --cloud --env <id>` and `codex exec --cloud resume <thread>`.
//! * **Follow** reads the thread through the ThreadService
//!   ([`ThreadReader`]) and maps it onto the task states with
//!   [`derive_state`]. A thread Codex's safety filter blocked is reported as
//!   such (`unknown`, detail `safety-blocked: …`), never as missing or
//!   failed.
//! * **Result** is the thread's completed file changes as a patch bundle
//!   ([`crate::patch`]) that `ah cloud land` applies with `git am --3way`.
//!   How a thread's changes reach GitHub as a branch is a CENV-M0 probe, so
//!   no branch is reported until that route is measured.
//! * **Answer** is unsupported: approvals are answered in the Codex app.
//!
//! **The install script runs nowhere.** Codex stores an API-published
//! `install_script` but runs it only in the web app's onboarding thread,
//! and its agent user has no root or `sudo`, so it cannot create `/nix`
//! (CODEX-M1 and Track G, 2026-12-16). Apply therefore writes the rendered
//! script, and [`apply_caveats`] says, for every apply and launch, that a
//! task starts without the bundle until CENV-M0 settles a restore route.

use std::path::PathBuf;
use std::sync::Arc;

use ah_cloud_sessions::cloud_service::{
    Account, Answer, Binding, CloudService, Cursor, EnvironmentRef, PendingRequest,
    ServiceCapabilities, ServiceError, ServiceEvent, SessionRef, TaskResult, TaskSpec, UserMessage,
    unsupported,
};
use ah_cloud_sessions::state::CloudState;
use ah_cloud_sessions::{RenderedEnvironment, ServiceId};
use serde::Deserialize;

use crate::client::EnvironmentClient;
use crate::error::CodexCloudError;
use crate::exec::{ExecError, ExecLauncher, ExecRequest};
use crate::model::{
    EnvironmentConfig, EnvironmentSettings, EnvironmentUpdate, ListScope, MetadataChange,
    NetworkPolicy, Repository, SettingsChange, ShareSettings,
};
use crate::patch::format_patch;
use crate::repos::RepoResolver;
use crate::threads::{ThreadError, ThreadReader, ThreadStatus, ThreadView, TurnStatus, TurnView};

/// The rendered configuration's path (`ah_cloud_sessions::render::codex`).
pub const CONFIG_ARTIFACT: &str = "settings/environment-config.json";
/// The rendered install script's path.
pub const INSTALL_SCRIPT_ARTIFACT: &str = "settings/install-script.sh";
/// The detail prefix of a thread the safety filter blocked.
pub const SAFETY_BLOCKED: &str = "safety-blocked";

/// Why a Codex environment does not restore the bundle, said on every apply
/// and launch of an environment that has an install script (module docs).
pub fn apply_caveats(rendered: &RenderedEnvironment) -> Vec<String> {
    if rendered.service != ServiceId::Codex
        || rendered
            .artifacts
            .get(INSTALL_SCRIPT_ARTIFACT)
            .is_none_or(|a| a.content.trim().is_empty())
    {
        return Vec::new();
    }
    vec![
        format!(
            "Codex stores the install script of {} but runs none for an API-published \
             configuration (CODEX-M1, Track G, 2026-12-16): a task starts without the bundle's \
             restore and without the on-start commands",
            rendered.service_name
        ),
        format!(
            "the Codex agent user has no root or sudo, so the Nix half of bundle {} (/nix/store) \
             cannot be created inside a task; restoring it needs the route CENV-M0 settles \
             (a privileged onboarding phase, rootless Nix in a user namespace, or a relocated \
             store)",
            rendered.bundle.selector
        ),
    ]
}

/// Said at every launch: the task's environment has no bundle (module
/// docs; [`apply_caveats`] says why at apply).
pub const LAUNCH_CAVEAT: &str = "note: Codex runs no install script in a thread started on an \
     API-published environment, so this task starts without the bundle's restore \
     (`ah cloud env apply` says why)";

/// The rendered configuration (`settings/environment-config.json`).
#[derive(Debug, Deserialize)]
struct RenderedConfig {
    name: String,
    #[serde(default)]
    repositories: Vec<String>,
    network_policy: NetworkPolicy,
    share_settings: ShareSettings,
}

/// The task state of a thread read and its turns, and the detail shown with
/// it (`ServiceEvent`; spec § The `CloudService` trait: one mapping
/// function per service). Turns are oldest first; the last one decides once
/// no turn runs.
pub fn derive_state(thread: &ThreadView, turns: &[TurnView]) -> (CloudState, String) {
    let last = turns.last();
    match &thread.status {
        ThreadStatus::Active {
            waiting_on_approval: true,
            ..
        } => (
            CloudState::WaitingApproval,
            "active: waiting on approval".into(),
        ),
        ThreadStatus::Active {
            waiting_on_user_input: true,
            ..
        } => (CloudState::Idle, "active: waiting on user input".into()),
        ThreadStatus::Active { .. } => (CloudState::Running, "active".into()),
        ThreadStatus::SystemError => (CloudState::Failed, "system error".into()),
        ThreadStatus::Unknown => (CloudState::Unknown, "no thread status".into()),
        ThreadStatus::Idle | ThreadStatus::NotLoaded => {
            let rest = if thread.status == ThreadStatus::Idle {
                "idle"
            } else {
                "not loaded"
            };
            match last.map(|t| (t.status, t.error.as_deref())) {
                None => (CloudState::Unknown, format!("{rest}: no turn")),
                Some((TurnStatus::Completed, _)) => {
                    (CloudState::Finished, format!("{rest}: turn completed"))
                }
                Some((TurnStatus::Failed, Some(error)))
                    if crate::threads::is_safety_block(error) =>
                {
                    (CloudState::Unknown, format!("{SAFETY_BLOCKED}: {error}"))
                }
                Some((TurnStatus::Failed, error)) => (
                    CloudState::Failed,
                    format!("{rest}: turn failed: {}", error.unwrap_or("no message")),
                ),
                Some((TurnStatus::Interrupted, _)) => {
                    (CloudState::Idle, format!("{rest}: turn interrupted"))
                }
                Some((TurnStatus::InProgress, _)) => {
                    (CloudState::Running, format!("{rest}: turn in progress"))
                }
                Some((TurnStatus::Unknown(v), _)) => {
                    (CloudState::Unknown, format!("{rest}: turn status {v}"))
                }
            }
        }
    }
}

/// Whether `id` is a thread id the registry and the CLI's arguments accept:
/// 5 to 128 letters, digits, `-`, `_`, `.` and `:` (spec § Commands).
pub fn is_thread_id(id: &str) -> bool {
    (5..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn service_error(code: &str, message: impl Into<String>) -> ServiceError {
    ServiceError::Service {
        service: ServiceId::Codex,
        code: code.to_owned(),
        message: message.into(),
    }
}

fn from_cloud(e: &CodexCloudError) -> ServiceError {
    service_error(e.code(), e.to_string())
}

fn from_thread(e: &ThreadError) -> ServiceError {
    service_error(e.code(), e.to_string())
}

fn from_exec(e: &ExecError) -> ServiceError {
    service_error(e.code(), e.to_string())
}

/// Codex Cloud through one login (module docs).
pub struct CodexService {
    environments: EnvironmentClient,
    threads: Arc<dyn ThreadReader>,
    launcher: ExecLauncher,
    resolver: Arc<dyn RepoResolver>,
    patch_dir: PathBuf,
    author: Option<String>,
}

impl CodexService {
    /// The service over its four transports; patches are written under
    /// `patch_dir`.
    pub fn new(
        environments: EnvironmentClient,
        threads: Arc<dyn ThreadReader>,
        launcher: ExecLauncher,
        resolver: Arc<dyn RepoResolver>,
        patch_dir: PathBuf,
    ) -> Self {
        Self {
            environments,
            threads,
            launcher,
            resolver,
            patch_dir,
            author: None,
        }
    }

    /// The same service writing patches as `author` (`Name <email>`).
    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        self.author = Some(author.into());
        self
    }

    /// The settings `rendered` asks for, its repositories resolved.
    async fn settings_of(
        &self,
        rendered: &RenderedEnvironment,
    ) -> Result<(RenderedConfig, Vec<Repository>, Option<String>), ServiceError> {
        if rendered.service != ServiceId::Codex {
            return Err(service_error(
                "invalid_declaration",
                format!(
                    "a {} rendering cannot be applied to Codex",
                    rendered.service
                ),
            ));
        }
        let config_text =
            rendered.artifacts.get(CONFIG_ARTIFACT).map(|a| a.content.as_str()).ok_or_else(
                || {
                    service_error(
                        "invalid_declaration",
                        format!("the rendering has no {CONFIG_ARTIFACT}"),
                    )
                },
            )?;
        let config: RenderedConfig = serde_json::from_str(config_text)
            .map_err(|e| service_error("invalid_declaration", format!("{CONFIG_ARTIFACT}: {e}")))?;
        let mut repositories = Vec::with_capacity(config.repositories.len());
        for slug in &config.repositories {
            let repo = self
                .resolver
                .resolve(slug)
                .await
                .map_err(|e| service_error("repository_unresolved", e.to_string()))?;
            repositories.push(repo);
        }
        let install_script = rendered
            .artifacts
            .get(INSTALL_SCRIPT_ARTIFACT)
            .map(|a| a.content.clone())
            .filter(|s| !s.trim().is_empty());
        Ok((config, repositories, install_script))
    }

    /// Creates and publishes, or adopts the one existing configuration named
    /// `name` (a binding lost on this device must not create a duplicate).
    async fn create_or_adopt(
        &self,
        config: &RenderedConfig,
        update: &EnvironmentUpdate,
        settings: EnvironmentSettings,
    ) -> Result<EnvironmentConfig, ServiceError> {
        let existing: Vec<_> = self
            .environments
            .list(ListScope::User)
            .await
            .map_err(|e| from_cloud(&e))?
            .into_iter()
            .filter(|e| e.name == config.name && e.is_owner != Some(false))
            .collect();
        match existing.as_slice() {
            [] => self
                .environments
                .create_and_publish(&settings)
                .await
                .map_err(|e| from_cloud(&e)),
            [one] => self
                .environments
                .update_and_publish(&one.id, update)
                .await
                .map_err(|e| from_cloud(&e)),
            many => Err(service_error(
                "ambiguous_environment",
                format!(
                    "{} Codex environment configurations are named {:?} ({}); remove the extra \
                     ones in the Codex web app, or rename the environment's services.codex.name",
                    many.len(),
                    config.name,
                    many.iter().map(|e| e.id.as_str()).collect::<Vec<_>>().join(", ")
                ),
            )),
        }
    }
}

#[async_trait::async_trait]
impl CloudService for CodexService {
    fn id(&self) -> ServiceId {
        ServiceId::Codex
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
        let configs = self.environments.list(ListScope::User).await.map_err(|e| from_cloud(&e))?;
        Ok(configs
            .into_iter()
            .map(|c| EnvironmentRef {
                id: c.id,
                name: c.name,
            })
            .collect())
    }

    async fn apply_environment(
        &self,
        acct: &Account,
        rendered: &RenderedEnvironment,
        current: Option<&Binding>,
    ) -> Result<Binding, ServiceError> {
        let (config, repositories, install_script) = self.settings_of(rendered).await?;
        let update = EnvironmentUpdate {
            metadata: MetadataChange {
                name: Some(config.name.clone()),
                ..MetadataChange::default()
            },
            settings: SettingsChange {
                repositories: Some(repositories.clone()),
                install_script: install_script.clone(),
                cwd: None,
                network_policy: Some(config.network_policy.clone()),
            },
        };
        let settings = EnvironmentSettings {
            name: config.name.clone(),
            description: Some(format!(
                "Agent Harbor environment {} (ah cloud env apply)",
                rendered.environment
            )),
            repositories,
            install_script,
            cwd: None,
            network_policy: config.network_policy.clone(),
            share_settings: config.share_settings,
        };
        let published = match current.map(|b| b.environment_id.as_str()).filter(|id| !id.is_empty())
        {
            Some(id) => match self.environments.update_and_publish(id, &update).await {
                Ok(published) => published,
                // Deleted on the service since the last apply: the binding
                // is stale, and the environment is created again.
                Err(CodexCloudError::NotFound { .. }) => {
                    self.create_or_adopt(&config, &update, settings).await?
                }
                Err(e) => return Err(from_cloud(&e)),
            },
            None => self.create_or_adopt(&config, &update, settings).await?,
        };
        Ok(Binding {
            service: ServiceId::Codex,
            account: acct.0.clone(),
            environment: rendered.environment.clone(),
            environment_id: published.id,
            digest: String::new(),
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
        if env.service != ServiceId::Codex || env.environment_id.is_empty() {
            return Err(service_error(
                "not_applied",
                format!(
                    "environment {} has no Codex binding; run `ah cloud env apply {} --service \
                     codex` first",
                    env.environment, env.environment
                ),
            ));
        }
        if task.prompt.trim().is_empty() {
            return Err(service_error("usage", "the prompt is empty"));
        }
        let admitted = self
            .launcher
            .run(&ExecRequest::Start {
                environment_id: env.environment_id.clone(),
                prompt: task.prompt.clone(),
            })
            .await
            .map_err(|e| from_exec(&e))?;
        if !is_thread_id(&admitted.thread_id) {
            return Err(service_error(
                "decode_error",
                format!(
                    "the Codex CLI reported an invalid thread id {:?}",
                    admitted.thread_id
                ),
            ));
        }
        Ok(SessionRef {
            service: ServiceId::Codex,
            account: acct.0.clone(),
            session_id: admitted.thread_id,
        })
    }

    async fn poll(
        &self,
        s: &SessionRef,
        since: Cursor,
    ) -> Result<(Vec<ServiceEvent>, Cursor), ServiceError> {
        let (state, detail, at_ms) = match self.threads.read_thread(&s.session_id).await {
            Ok(thread) => {
                let turns = match self.threads.list_turns(&s.session_id).await {
                    Ok(turns) => turns,
                    Err(ThreadError::SafetyBlocked { message, .. }) => {
                        let detail = format!("{SAFETY_BLOCKED}: {message}");
                        return Ok(emit(since, CloudState::Unknown, detail, None));
                    }
                    Err(e) => return Err(from_thread(&e)),
                };
                let (state, detail) = derive_state(&thread, &turns);
                (
                    state,
                    detail,
                    thread.updated_at.map(|t| t.saturating_mul(1000)),
                )
            }
            Err(ThreadError::SafetyBlocked { message, .. }) => (
                CloudState::Unknown,
                format!("{SAFETY_BLOCKED}: {message}"),
                None,
            ),
            Err(e) => return Err(from_thread(&e)),
        };
        Ok(emit(since, state, detail, at_ms))
    }

    async fn send(&self, s: &SessionRef, msg: &UserMessage) -> Result<(), ServiceError> {
        if !is_thread_id(&s.session_id) {
            return Err(service_error(
                "usage",
                format!("{:?} is not a Codex thread id", s.session_id),
            ));
        }
        self.launcher
            .run(&ExecRequest::Resume {
                thread_id: s.session_id.clone(),
                message: msg.0.clone(),
            })
            .await
            .map(|_| ())
            .map_err(|e| from_exec(&e))
    }

    async fn answer(
        &self,
        _s: &SessionRef,
        _req: &PendingRequest,
        _a: Answer,
    ) -> Result<(), ServiceError> {
        Err(unsupported(
            ServiceId::Codex,
            "answer a request",
            "Codex Cloud approvals are answered in the Codex app; the ThreadService reply is not \
             implemented",
        ))
    }

    async fn result(&self, s: &SessionRef) -> Result<TaskResult, ServiceError> {
        let thread = self.threads.read_thread(&s.session_id).await.map_err(|e| from_thread(&e))?;
        if matches!(thread.status, ThreadStatus::Active { .. }) {
            return Ok(TaskResult::None);
        }
        let items = self.threads.list_items(&s.session_id).await.map_err(|e| from_thread(&e))?;
        if items.file_changes.is_empty() {
            return Ok(TaskResult::None);
        }
        let git = thread.git.clone().unwrap_or_default();
        let subject = thread.title.clone().unwrap_or_default();
        let text = format_patch(
            &s.session_id,
            &subject,
            self.author.as_deref(),
            git.sha.as_deref(),
            &items.file_changes,
        )
        .map_err(|e| service_error(e.code(), e.to_string()))?;
        // `<stem>.<repo>.patch`: the name `ah cloud land` checks against the
        // checkout's repository (CLD-AREQ8).
        let repo = git.origin_url.as_deref().and_then(repo_name_of).ok_or_else(|| {
            service_error(
                "no_repository",
                format!(
                    "Codex thread {} names no repository (GitInfo origin), so its patch cannot \
                     be matched to a checkout",
                    s.session_id
                ),
            )
        })?;
        std::fs::create_dir_all(&self.patch_dir)
            .map_err(|e| service_error("io_error", format!("{}: {e}", self.patch_dir.display())))?;
        let path = self.patch_dir.join(format!("codex-{}.{repo}.patch", s.session_id));
        std::fs::write(&path, text)
            .map_err(|e| service_error("io_error", format!("{}: {e}", path.display())))?;
        Ok(TaskResult::Patch {
            path: path.display().to_string(),
        })
    }
}

/// The poll answer: one event when the state or detail changed since the
/// cursor, which records them.
fn emit(
    since: Cursor,
    state: CloudState,
    detail: String,
    at_ms: Option<i64>,
) -> (Vec<ServiceEvent>, Cursor) {
    let mark = format!("{state}|{detail}");
    if since.0.as_deref() == Some(mark.as_str()) {
        return (Vec::new(), since);
    }
    (
        vec![ServiceEvent {
            state,
            detail,
            at_ms,
        }],
        Cursor(Some(mark)),
    )
}

/// The repository name of a git URL (`https://github.com/o/r.git`,
/// `git@github.com:o/r.git`): its last path component without `.git`, when
/// that is a plain name.
pub fn repo_name_of(url: &str) -> Option<String> {
    let last = url.trim_end_matches('/').rsplit(['/', ':']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    (!name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
    .then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(status: ThreadStatus) -> ThreadView {
        ThreadView {
            id: "t-00001".into(),
            title: None,
            status,
            git: None,
            updated_at: None,
        }
    }

    fn turn(status: TurnStatus, error: Option<&str>) -> TurnView {
        TurnView {
            id: "u".into(),
            status,
            error: error.map(str::to_owned),
            started_at: None,
            completed_at: None,
        }
    }

    #[test]
    fn every_thread_and_turn_status_maps_to_a_state() {
        use CloudState::*;
        let active = |a, i| ThreadStatus::Active {
            waiting_on_approval: a,
            waiting_on_user_input: i,
        };
        let cases: Vec<(ThreadStatus, Vec<TurnView>, CloudState)> = vec![
            (active(false, false), vec![], Running),
            (active(true, false), vec![], WaitingApproval),
            (active(false, true), vec![], Idle),
            (ThreadStatus::SystemError, vec![], Failed),
            (ThreadStatus::Unknown, vec![], Unknown),
            (ThreadStatus::Idle, vec![], Unknown),
            (
                ThreadStatus::Idle,
                vec![turn(TurnStatus::Completed, None)],
                Finished,
            ),
            (
                ThreadStatus::NotLoaded,
                vec![
                    turn(TurnStatus::Failed, None),
                    turn(TurnStatus::Completed, None),
                ],
                Finished,
            ),
            (
                ThreadStatus::Idle,
                vec![turn(TurnStatus::Failed, Some("oom"))],
                Failed,
            ),
            (
                ThreadStatus::Idle,
                vec![turn(TurnStatus::Interrupted, None)],
                Idle,
            ),
            (
                ThreadStatus::NotLoaded,
                vec![turn(TurnStatus::InProgress, None)],
                Running,
            ),
            (
                ThreadStatus::Idle,
                vec![turn(TurnStatus::Unknown(9), None)],
                Unknown,
            ),
        ];
        for (status, turns, want) in cases {
            let (got, detail) = derive_state(&thread(status.clone()), &turns);
            assert_eq!(got, want, "{status:?} {turns:?}: {detail}");
        }
    }

    #[test]
    fn a_safety_failure_is_its_own_detail_not_a_failure() {
        let (state, detail) = derive_state(
            &thread(ThreadStatus::Idle),
            &[turn(TurnStatus::Failed, Some("flagged under cyber_policy"))],
        );
        assert_eq!(state, CloudState::Unknown);
        assert!(detail.starts_with(SAFETY_BLOCKED), "{detail}");
    }

    #[test]
    fn poll_emits_only_on_change() {
        let (events, cursor) = emit(
            Cursor::default(),
            CloudState::Running,
            "active".into(),
            None,
        );
        assert_eq!(events.len(), 1);
        let (events, same) = emit(cursor.clone(), CloudState::Running, "active".into(), None);
        assert!(events.is_empty());
        assert_eq!(same, cursor);
        let (events, _) = emit(cursor, CloudState::Finished, "idle".into(), Some(5));
        assert_eq!(events[0].state, CloudState::Finished);
    }

    #[test]
    fn repository_names_and_thread_ids() {
        assert_eq!(
            repo_name_of("https://github.com/o/r.git").as_deref(),
            Some("r")
        );
        assert_eq!(
            repo_name_of("git@github.com:o/io-mon.git").as_deref(),
            Some("io-mon")
        );
        assert_eq!(
            repo_name_of("https://github.com/o/r/").as_deref(),
            Some("r")
        );
        assert_eq!(repo_name_of("https://github.com/o/.."), None);
        assert!(is_thread_id("6b228234-6c14-83ed-94cb-f46c9d472045"));
        assert!(!is_thread_id("abc"));
        assert!(!is_thread_id("t; rm -rf /"));
    }
}
