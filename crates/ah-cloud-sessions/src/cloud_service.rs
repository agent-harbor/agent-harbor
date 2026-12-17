// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `CloudService` trait: one managed cloud coding service, behind one
//! interface (`specs/Cloud-Environments.md` § The `CloudService` trait and
//! the registry, CENV-D4).
//!
//! Implementations live beside their transport (HTTP client, CLI wrapper,
//! pty driver, browser route) and are tested against fixtures of the
//! service's real answers. A capability a service lacks answers
//! [`ServiceError::Unsupported`], which the attention list shows as "needs
//! the service's UI"; nothing is guessed.

use serde::{Deserialize, Serialize};

use crate::access::AccessFragment;
use crate::declaration::{DeclarationError, DeclaredEnvironment};
use crate::render::RenderedEnvironment;
use crate::service::ServiceId;
use crate::state::CloudState;

/// Why a service call failed. Never carries a credential.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    /// The service has no route for this operation (yet, or at all).
    #[error("{service} cannot {operation}: {reason}")]
    Unsupported {
        /// The service.
        service: ServiceId,
        /// What was asked (`apply an environment`, `answer`, …).
        operation: &'static str,
        /// Why, naming what would provide it (a probe, a milestone, the UI).
        reason: String,
    },
    /// The declaration or its rendering was refused.
    #[error(transparent)]
    Declaration(#[from] DeclarationError),
    /// The service refused or failed the call.
    #[error("{service}: {message}")]
    Service {
        /// The service.
        service: ServiceId,
        /// The stable code (`login_expired`, `not_found`, …).
        code: String,
        /// What went wrong, one sentence.
        message: String,
    },
}

impl ServiceError {
    /// The stable error code.
    pub fn code(&self) -> &str {
        match self {
            Self::Unsupported { .. } => "unsupported",
            Self::Declaration(_) => "invalid_declaration",
            Self::Service { code, .. } => code,
        }
    }
}

/// What a service offers for each layer (the routes of the spec's table).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ServiceCapabilities {
    /// `apply_environment` writes the environment.
    pub apply_environment: bool,
    /// `list_environments` reads them.
    pub list_environments: bool,
    /// `launch` starts a task.
    pub launch: bool,
    /// `poll` follows one.
    pub follow: bool,
    /// `send` adds a user message.
    pub send: bool,
    /// `answer` answers a pending request (an approval).
    pub answer: bool,
}

/// One account on a service (a label the operator's credential store
/// resolves; never a credential).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Account(pub String);

/// An environment as the service lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentRef {
    /// The service's id for it.
    pub id: String,
    /// Its name on the service.
    pub name: String,
}

/// Which rendered digest a service environment carries
/// (spec § Layers, "The binding").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// The service.
    pub service: ServiceId,
    /// The account.
    pub account: String,
    /// The declared environment.
    pub environment: String,
    /// The service's id of the environment (or project, repository).
    pub environment_id: String,
    /// The rendered digest it was last applied with (`sha256:<hex>`).
    pub digest: String,
    /// When it was applied, Unix milliseconds.
    pub applied_at_ms: i64,
    /// Whether `--allow-unfit` was given (CENV-D7 records it).
    #[serde(default)]
    pub allow_unfit: bool,
}

/// A task to launch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpec {
    /// The prompt.
    pub prompt: String,
    /// The repositories (`owner/name`) and their revision.
    pub repos: Vec<String>,
    /// The batch and task keys the registry records.
    pub batch_id: String,
    /// The task key.
    pub task_key: String,
    /// The revision to start from (a branch; `None`: the repository's
    /// default branch).
    #[serde(default)]
    pub revision: Option<String>,
}

/// A launched session.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionRef {
    /// The service.
    pub service: ServiceId,
    /// The account.
    pub account: String,
    /// The service's session id.
    pub session_id: String,
}

/// Where a `poll` resumes (opaque to the core).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor(pub Option<String>);

/// What a service reported about a session, mapped onto CLD-AREQ2's states
/// by the service's own mapping function.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceEvent {
    /// The state the service's answer maps to (`unknown` when it cannot
    /// say; never guessed).
    pub state: CloudState,
    /// The service's own words for it (status, worker status, …).
    pub detail: String,
    /// When, Unix milliseconds, when the service says.
    pub at_ms: Option<i64>,
}

/// A user message to send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMessage(pub String);

/// A request the session waits on (an approval).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRequest {
    /// The service's request id.
    pub request_id: String,
    /// The tool, when the request names one.
    pub tool: Option<String>,
    /// The tool's input as the request gives it (an allow echoes it back);
    /// never persisted.
    #[serde(skip)]
    pub input: Option<serde_json::Value>,
}

/// The answer to a pending request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Answer {
    /// Allow.
    Allow,
    /// Deny.
    Deny,
}

/// What a finished task produced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TaskResult {
    /// A branch in a repository.
    Branch {
        /// `owner/name`, when the service names it.
        repo: Option<String>,
        /// The branch.
        branch: String,
    },
    /// A pull request.
    PullRequest {
        /// Its URL.
        url: String,
    },
    /// A patch bundle written by the session.
    Patch {
        /// Where it was saved.
        path: String,
    },
    /// Nothing yet.
    None,
}

/// One managed cloud coding service.
#[async_trait::async_trait]
pub trait CloudService: Send + Sync {
    /// Which service this is.
    fn id(&self) -> ServiceId;

    /// The routes it offers.
    fn capabilities(&self) -> ServiceCapabilities;

    /// Render `env` with `access` (pure; CENV-AREQ1). The default is the
    /// shared renderer of [`crate::render`].
    fn render(
        &self,
        env: &DeclaredEnvironment,
        access: &AccessFragment,
    ) -> Result<RenderedEnvironment, ServiceError> {
        Ok(crate::render::render(self.id(), env, access)?)
    }

    /// The account's environments on the service.
    async fn list_environments(&self, acct: &Account) -> Result<Vec<EnvironmentRef>, ServiceError>;

    /// Write `rendered` into the account's environment and answer the
    /// binding that records it. Called only when the digest changed
    /// ([`crate::binding::plan_apply`]).
    async fn apply_environment(
        &self,
        acct: &Account,
        rendered: &RenderedEnvironment,
        current: Option<&Binding>,
    ) -> Result<Binding, ServiceError>;

    /// Launch a task in the bound environment.
    async fn launch(
        &self,
        acct: &Account,
        env: &Binding,
        task: &TaskSpec,
    ) -> Result<SessionRef, ServiceError>;

    /// The session's events since `since`.
    async fn poll(
        &self,
        s: &SessionRef,
        since: Cursor,
    ) -> Result<(Vec<ServiceEvent>, Cursor), ServiceError>;

    /// Send a user message.
    async fn send(&self, s: &SessionRef, msg: &UserMessage) -> Result<(), ServiceError>;

    /// Answer a pending request.
    async fn answer(
        &self,
        s: &SessionRef,
        req: &PendingRequest,
        a: Answer,
    ) -> Result<(), ServiceError>;

    /// The task's result.
    async fn result(&self, s: &SessionRef) -> Result<TaskResult, ServiceError>;
}

/// The [`ServiceError::Unsupported`] of `service` for `operation`.
pub fn unsupported(
    service: ServiceId,
    operation: &'static str,
    reason: impl Into<String>,
) -> ServiceError {
    ServiceError::Unsupported {
        service,
        operation,
        reason: reason.into(),
    }
}

/// The milestone that implements `service`'s [`CloudService`]
/// (`milestones/2026-12-15-Cloud-Environments.milestones.org`).
pub const fn implementing_milestone(service: ServiceId) -> &'static str {
    match service {
        ServiceId::Claude => "CENV-M4",
        ServiceId::Cursor => "CENV-M5",
        ServiceId::Copilot => "CENV-M6",
        ServiceId::Codex => "CENV-M7",
        ServiceId::Antigravity => "CENV-M8",
    }
}

/// A service whose [`CloudService`] is a later milestone: it renders (the
/// renderers are shared), and every call that would reach the service
/// answers [`ServiceError::Unsupported`] naming that milestone. `--service`
/// accepts every service from the start, and says what is missing rather
/// than failing on an unknown name.
#[derive(Clone, Copy, Debug)]
pub struct PlannedService(pub ServiceId);

impl PlannedService {
    fn not_yet(&self, operation: &'static str) -> ServiceError {
        unsupported(
            self.0,
            operation,
            format!(
                "its implementation is milestone {}",
                implementing_milestone(self.0)
            ),
        )
    }
}

#[async_trait::async_trait]
impl CloudService for PlannedService {
    fn id(&self) -> ServiceId {
        self.0
    }

    fn capabilities(&self) -> ServiceCapabilities {
        ServiceCapabilities::default()
    }

    async fn list_environments(
        &self,
        _acct: &Account,
    ) -> Result<Vec<EnvironmentRef>, ServiceError> {
        Err(self.not_yet("list environments"))
    }

    async fn apply_environment(
        &self,
        _acct: &Account,
        _rendered: &RenderedEnvironment,
        _current: Option<&Binding>,
    ) -> Result<Binding, ServiceError> {
        Err(self.not_yet("apply an environment"))
    }

    async fn launch(
        &self,
        _acct: &Account,
        _env: &Binding,
        _task: &TaskSpec,
    ) -> Result<SessionRef, ServiceError> {
        Err(self.not_yet("launch"))
    }

    async fn poll(
        &self,
        _s: &SessionRef,
        _since: Cursor,
    ) -> Result<(Vec<ServiceEvent>, Cursor), ServiceError> {
        Err(self.not_yet("follow a task"))
    }

    async fn send(&self, _s: &SessionRef, _msg: &UserMessage) -> Result<(), ServiceError> {
        Err(self.not_yet("send a message"))
    }

    async fn answer(
        &self,
        _s: &SessionRef,
        _req: &PendingRequest,
        _a: Answer,
    ) -> Result<(), ServiceError> {
        Err(self.not_yet("answer a request"))
    }

    async fn result(&self, _s: &SessionRef) -> Result<TaskResult, ServiceError> {
        Err(self.not_yet("read a result"))
    }
}
