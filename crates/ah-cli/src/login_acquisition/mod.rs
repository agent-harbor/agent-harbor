// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform login-acquisition orchestration.
//!
//! Reuses the Electron `verifyLogin` adapter path for status checks and, on
//! Linux/macOS, best-effort browser-session import before interactive fallback.

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod import;

mod gateway;
pub use gateway::{RestLoginRequestGateway, discover_rest_login_gateway};

use crate::cloud_coding::{self, ChatService};
#[cfg(target_os = "linux")]
use crate::display_session::{LinuxLocalDesktopDetector, LinuxLoginSurface};
#[cfg(target_os = "linux")]
use crate::use_cmd::desktop::login_session_cmd::{
    LoginService, LoginSessionBrowser, LoginSessionSurface,
};
// `run_login_session_with_profile_dir` is `#[cfg(target_os = "linux")]` in
// its defining module (novnc/vnc surfaces are Linux-only for now), so the
// import must be Linux-gated too; `acquire_interactively` bails on other
// targets below.
#[cfg(target_os = "linux")]
use crate::use_cmd::desktop::login_session_cmd::run_login_session_with_profile_dir;
use ah_browser_detect::BrowserSurvey;
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use browser_credentials_migration::Cookie;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoginAcquisitionTrigger {
    InitialAuthentication,
    SessionExpired,
    ManualReauth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderLoginClass {
    EmbeddedOk,
    OAuthGated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InteractiveBrowser {
    EmbeddedAutomation,
    RealBrowser,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoginSurface {
    LocalDesktop,
    RemoteView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcquisitionStep {
    StatusCheck,
    BrowserSurvey,
    SessionImport,
    /// The unattended email sign-in (the live Claude email-login driver).
    EmailLogin,
    BrowserSelection,
    LoginSurface,
    FinalStatusCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProgressState {
    Started,
    Succeeded,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginAcquisitionProgress {
    pub step: AcquisitionStep,
    pub state: ProgressState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub trait ProgressReporter {
    fn report(&mut self, progress: LoginAcquisitionProgress);
}

#[derive(Default)]
pub struct NoopProgressReporter;

impl ProgressReporter for NoopProgressReporter {
    fn report(&mut self, _progress: LoginAcquisitionProgress) {}
}

pub struct StderrProgressReporter;

impl ProgressReporter for StderrProgressReporter {
    #[allow(clippy::disallowed_methods)]
    fn report(&mut self, progress: LoginAcquisitionProgress) {
        let step = match progress.step {
            AcquisitionStep::StatusCheck => "status",
            AcquisitionStep::BrowserSurvey => "survey",
            AcquisitionStep::SessionImport => "import",
            AcquisitionStep::EmailLogin => "email-login",
            AcquisitionStep::BrowserSelection => "browser",
            AcquisitionStep::LoginSurface => "surface",
            AcquisitionStep::FinalStatusCheck => "verify",
        };
        let state = match progress.state {
            ProgressState::Started => "started",
            ProgressState::Succeeded => "ok",
            ProgressState::Skipped => "skipped",
            ProgressState::Failed => "failed",
        };
        match progress.message {
            Some(message) => eprintln!("login acquisition [{step}] {state}: {message}"),
            None => eprintln!("login acquisition [{step}] {state}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCheck {
    pub authenticated: bool,
    pub username: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportAttempt {
    pub imported: bool,
    pub skipped_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveLoginRequest {
    pub service: ChatService,
    pub profile_path: PathBuf,
    pub provider_class: ProviderLoginClass,
    pub browser: InteractiveBrowser,
    pub surface: LoginSurface,
    pub trigger: LoginAcquisitionTrigger,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveLoginResult {
    pub completed: bool,
    pub detail: Option<String>,
}

/// A request to raise a durable [`LoginRequest`](ah_rest_api_contract::LoginRequest)
/// for an interactive provider login (Interactive-Login-Requests M1).
///
/// This is the parameter the orchestrator hands the [`LoginRequestGateway`] in
/// place of the old ad-hoc `acquire_interactively` tail: rather than driving a
/// timeout-bound browser window inline, the orchestrator *raises* a durable
/// request and hands control to the gateway's durable wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaiseLoginRequest {
    pub service: ChatService,
    pub profile_path: PathBuf,
    pub provider_class: ProviderLoginClass,
    pub surface: LoginSurface,
    pub trigger: LoginAcquisitionTrigger,
    /// Optional owning task (absent for a bare `ah ask`).
    pub task_id: Option<String>,
    /// Optional parked session to resume through `Session::deliver` on completion.
    pub session_id: Option<String>,
}

/// The terminal outcome of a durable [`LoginRequest`] the requester blocked on.
///
/// Mirrors the `LoginStatus` terminal states the requester cares about: a
/// `Completed` request means "retry the provider query"; `Withdrawn`/`Expired`
/// means "fail cleanly".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginWaitOutcome {
    /// The login was completed (the automation profile is authenticated); the
    /// requester should retry the provider call.
    Completed,
    /// The request was withdrawn (requester death / user cancel).
    Withdrawn,
    /// The request expired after its generous outer bound.
    Expired,
}

/// The durable park/resume seam for an interactive login (Interactive-Login-
/// Requests M1, normative decision 2).
///
/// This replaces the ad-hoc, timeout-bound `acquire_interactively` tail: the
/// orchestrator *raises* a durable [`LoginRequest`] (via the M0 store/REST
/// resource) and then *blocks durably* on it. A **task-less** `ah ask` long-polls
/// the request status; a **task-backed** caller parks its `Session` via
/// `Session::await_login` and is resumed by the `deliver` seam on completion. The
/// gateway abstracts which of the two durable waits is used so `ensure_authenticated`
/// stays independent of the entry point.
#[async_trait]
pub trait LoginRequestGateway: Send + Sync {
    /// Raise a durable login request, returning its stable request id. The
    /// surface is created and the request enters `Pending`.
    async fn raise(&self, request: RaiseLoginRequest) -> Result<String>;

    /// Block durably until the raised request reaches a terminal state, returning
    /// which terminal state it reached. For a task-less caller this long-polls
    /// the request status; for a task-backed caller the completion is delivered
    /// through `Session::deliver` and this resolves once the record is terminal.
    async fn wait_for_completion(&self, request_id: &str) -> Result<LoginWaitOutcome>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquisitionOutcome {
    pub service: ChatService,
    pub profile_path: PathBuf,
    pub provider_class: ProviderLoginClass,
    pub browser: Option<InteractiveBrowser>,
    pub imported: bool,
    pub trigger: LoginAcquisitionTrigger,
    pub username: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn expected_session_domains(service: ChatService) -> &'static [&'static str] {
    import::expected_session_domains(service)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn has_valid_imported_session(cookies: &[Cookie], service: ChatService) -> bool {
    import::has_valid_session_cookie(cookies, import::session_spec(service))
}

/// The task-less `ah ask` durable-login retry loop (Interactive-Login-Requests
/// M1, normative decision 2): run `provider_call`; if it fails an authentication
/// check, raise a durable `LoginRequest` through `gateway`, **block durably** on
/// it, and — only if the request `Completed` — retry `provider_call` exactly
/// once. `Withdrawn`/`Expired` fail cleanly with no retry.
///
/// This is the durable analog of the former in-line `block_on` reacquire arm: the
/// requester does not return a "login needed" signal for the caller to poll; it
/// blocks on the durable resource and retries on completion.
pub async fn block_on_login_and_retry<T, F, Fut>(
    gateway: &dyn LoginRequestGateway,
    request: RaiseLoginRequest,
    is_auth_error: impl Fn(&anyhow::Error) -> bool,
    mut provider_call: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    match provider_call().await {
        Ok(value) => Ok(value),
        Err(error) if is_auth_error(&error) => {
            let request_id = gateway.raise(request).await?;
            match gateway.wait_for_completion(&request_id).await? {
                LoginWaitOutcome::Completed => {
                    // Retry the provider call exactly once now the durable login
                    // request has completed and the session is authenticated.
                    provider_call().await
                }
                outcome @ (LoginWaitOutcome::Withdrawn | LoginWaitOutcome::Expired) => {
                    Err(anyhow!(
                        "login request {request_id} resolved {outcome:?} without completing: {error}"
                    ))
                }
            }
        }
        Err(error) => Err(error),
    }
}

#[async_trait]
pub trait LoginAcquisitionRuntime: Send + Sync {
    async fn verify_login(&self, service: ChatService, profile_path: &Path) -> Result<LoginCheck>;
    async fn survey_browsers(&self) -> Result<BrowserSurvey>;
    async fn select_login_surface(&self) -> Result<LoginSurface>;
    async fn import_session(
        &self,
        service: ChatService,
        profile_path: &Path,
        survey: &BrowserSurvey,
    ) -> Result<ImportAttempt>;
    async fn acquire_interactively(
        &self,
        request: InteractiveLoginRequest,
    ) -> Result<InteractiveLoginResult>;
}

/// What an unattended email sign-in ([`UnattendedEmailLogin`]) ended with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmailLoginAttempt {
    /// The driver signed the profile in (the orchestrator still re-checks
    /// with its own `verify_login`).
    Completed {
        /// What happened (metadata only).
        detail: String,
    },
    /// No email sign-in applies (another provider, no account bound to the
    /// profile, no email channel).
    NotApplicable(String),
    /// The driver ran and failed; the stable failure code and a secret-free
    /// message. The orchestrator falls through to its interactive path.
    Failed {
        /// The driver's failure code (`no-login-mail`, `step-up-required`, …).
        code: String,
        /// The message.
        detail: String,
    },
}

/// The unattended email sign-in step of [`LoginAcquisitionOrchestrator`]
/// (`specs/Email-Login-Link-Forwarding.md` § "Claude Email-Login Driver
/// (CM5)", "Orchestrator"): tried after the session import and before the
/// non-interactive refusal and the interactive login. The ah-cli
/// implementation is `credentials::email_login::ProfileEmailLogin`.
#[async_trait]
pub trait UnattendedEmailLogin: Send + Sync {
    /// Try to sign `profile_path` in to `service`. `non_interactive`: nobody
    /// is there to complete a human check, so one ends the attempt.
    async fn attempt(
        &self,
        service: ChatService,
        profile_path: &Path,
        non_interactive: bool,
    ) -> Result<EmailLoginAttempt>;
}

pub struct LoginAcquisitionOrchestrator<R> {
    runtime: R,
    /// When attached, the unattended email sign-in tried before the
    /// interactive fallback (and before the non-interactive refusal).
    email_login: Option<Arc<dyn UnattendedEmailLogin>>,
    /// When attached, the interactive fallback tail raises a durable
    /// [`LoginRequest`] through this gateway and blocks on it, instead of driving
    /// the ad-hoc `acquire_interactively` transport inline (Interactive-Login-
    /// Requests M1). When absent, the legacy interactive tail is used (kept so the
    /// transports and existing fixtures still work).
    login_gateway: Option<Arc<dyn LoginRequestGateway>>,
    /// Optional task id linked onto raised login requests (task-backed callers).
    task_id: Option<String>,
    /// Optional session id linked onto raised login requests (task-backed
    /// callers park this `Session` via `await_login`).
    session_id: Option<String>,
}

impl<R> LoginAcquisitionOrchestrator<R> {
    pub fn new(runtime: R) -> Self {
        Self {
            runtime,
            email_login: None,
            login_gateway: None,
            task_id: None,
            session_id: None,
        }
    }

    /// Attach the unattended email sign-in ([`UnattendedEmailLogin`]): when
    /// the status check and the session import leave the profile signed
    /// out, it is tried before the interactive login (and before
    /// `--non-interactive` gives up).
    pub fn with_email_login(mut self, email_login: Arc<dyn UnattendedEmailLogin>) -> Self {
        self.email_login = Some(email_login);
        self
    }

    /// Attach the durable [`LoginRequestGateway`] used to raise a `LoginRequest`
    /// on the interactive fallback (Interactive-Login-Requests M1). With a
    /// gateway attached, `ensure_authenticated` no longer drives the ad-hoc
    /// interactive tail; it raises a request and blocks on the durable wait.
    pub fn with_login_gateway(mut self, gateway: Arc<dyn LoginRequestGateway>) -> Self {
        self.login_gateway = Some(gateway);
        self
    }

    /// Link raised login requests to an owning `task_id` / `session_id` (a
    /// task-backed caller). Absent for a bare `ah ask`.
    pub fn with_owner(mut self, task_id: Option<String>, session_id: Option<String>) -> Self {
        self.task_id = task_id;
        self.session_id = session_id;
        self
    }
}

impl<R> LoginAcquisitionOrchestrator<R>
where
    R: LoginAcquisitionRuntime,
{
    /// The email sign-in step of [`Self::ensure_authenticated`]: `Some`
    /// outcome when the driver signed the profile in **and** the runtime's
    /// own `verify_login` agrees; `None` to fall through.
    #[allow(clippy::too_many_arguments)]
    async fn try_email_login(
        &self,
        email_login: &dyn UnattendedEmailLogin,
        service: ChatService,
        profile_path: &Path,
        provider_class: ProviderLoginClass,
        imported: bool,
        trigger: LoginAcquisitionTrigger,
        non_interactive: bool,
        reporter: &mut dyn ProgressReporter,
    ) -> Result<Option<AcquisitionOutcome>> {
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::EmailLogin,
            state: ProgressState::Started,
            message: Some(format!("trying the account's email sign-in for {service}")),
        });
        let attempt = match email_login.attempt(service, profile_path, non_interactive).await {
            Ok(attempt) => attempt,
            Err(error) => EmailLoginAttempt::Failed {
                code: "email-login-error".to_string(),
                detail: error.to_string(),
            },
        };
        match attempt {
            EmailLoginAttempt::Completed { detail } => {
                reporter.report(LoginAcquisitionProgress {
                    step: AcquisitionStep::EmailLogin,
                    state: ProgressState::Succeeded,
                    message: Some(detail),
                });
            }
            EmailLoginAttempt::NotApplicable(reason) => {
                reporter.report(LoginAcquisitionProgress {
                    step: AcquisitionStep::EmailLogin,
                    state: ProgressState::Skipped,
                    message: Some(reason),
                });
                return Ok(None);
            }
            EmailLoginAttempt::Failed { code, detail } => {
                reporter.report(LoginAcquisitionProgress {
                    step: AcquisitionStep::EmailLogin,
                    state: ProgressState::Failed,
                    message: Some(format!("{code}: {detail}")),
                });
                return Ok(None);
            }
        }
        // The authenticated probe independent of the driver: the runtime's
        // own check of the profile.
        let status = self.runtime.verify_login(service, profile_path).await?;
        if !status.authenticated {
            reporter.report(LoginAcquisitionProgress {
                step: AcquisitionStep::FinalStatusCheck,
                state: ProgressState::Failed,
                message: Some(format!("after the email sign-in: status={}", status.status)),
            });
            return Ok(None);
        }
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::FinalStatusCheck,
            state: ProgressState::Succeeded,
            message: Some("email sign-in verified".to_string()),
        });
        Ok(Some(AcquisitionOutcome {
            service,
            profile_path: profile_path.to_path_buf(),
            provider_class,
            browser: None,
            imported,
            trigger,
            username: status.username,
        }))
    }

    pub async fn ensure_authenticated(
        &self,
        service: ChatService,
        profile_path: impl Into<PathBuf>,
        trigger: LoginAcquisitionTrigger,
        non_interactive: bool,
        reporter: &mut dyn ProgressReporter,
    ) -> Result<AcquisitionOutcome> {
        let profile_path = profile_path.into();
        let provider_class = classify_provider(service);

        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::StatusCheck,
            state: ProgressState::Started,
            message: Some(format!("checking {}", service)),
        });
        let status = self.runtime.verify_login(service, &profile_path).await?;
        if status.authenticated {
            reporter.report(LoginAcquisitionProgress {
                step: AcquisitionStep::StatusCheck,
                state: ProgressState::Succeeded,
                message: Some("session already authenticated".to_string()),
            });
            return Ok(AcquisitionOutcome {
                service,
                profile_path,
                provider_class,
                browser: None,
                imported: false,
                trigger,
                username: status.username,
            });
        }
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::StatusCheck,
            state: ProgressState::Skipped,
            message: Some(format!("status={}", status.status)),
        });

        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::BrowserSurvey,
            state: ProgressState::Started,
            message: None,
        });
        let survey = self.runtime.survey_browsers().await?;
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::BrowserSurvey,
            state: ProgressState::Succeeded,
            message: Some(format!("found {} browser installs", survey.browsers.len())),
        });

        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::SessionImport,
            state: ProgressState::Started,
            message: None,
        });
        let import = self.runtime.import_session(service, &profile_path, &survey).await?;
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::SessionImport,
            state: if import.imported {
                ProgressState::Succeeded
            } else {
                ProgressState::Skipped
            },
            message: import.skipped_reason.clone(),
        });

        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::FinalStatusCheck,
            state: ProgressState::Started,
            message: Some("re-checking after import".to_string()),
        });
        let post_import_status = self.runtime.verify_login(service, &profile_path).await?;
        if post_import_status.authenticated {
            reporter.report(LoginAcquisitionProgress {
                step: AcquisitionStep::FinalStatusCheck,
                state: ProgressState::Succeeded,
                message: Some("import restored an authenticated session".to_string()),
            });
            return Ok(AcquisitionOutcome {
                service,
                profile_path,
                provider_class,
                browser: None,
                imported: import.imported,
                trigger,
                username: post_import_status.username,
            });
        }
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::FinalStatusCheck,
            state: ProgressState::Skipped,
            message: Some(format!("status={}", post_import_status.status)),
        });

        // The unattended email sign-in (the live Claude email-login driver):
        // after the import, before the interactive surface and before the
        // non-interactive refusal, because it needs nobody unless the
        // provider shows a human check. Any outcome other than a verified
        // sign-in falls through to the paths below.
        if let Some(email_login) = self.email_login.clone() {
            if let Some(outcome) = self
                .try_email_login(
                    email_login.as_ref(),
                    service,
                    &profile_path,
                    provider_class,
                    import.imported,
                    trigger,
                    non_interactive,
                    reporter,
                )
                .await?
            {
                return Ok(outcome);
            }
        }

        // Fail fast under `--non-interactive`: a headless caller cannot complete
        // an interactive login surface (noVNC / local desktop), so bail with the
        // provider's status instead of hanging on a surface no human drives.
        if non_interactive {
            reporter.report(LoginAcquisitionProgress {
                step: AcquisitionStep::LoginSurface,
                state: ProgressState::Skipped,
                message: Some("non-interactive: skipping interactive login".to_string()),
            });
            bail!(
                "not_authenticated: {} profile is not authenticated and \
                 --non-interactive forbids an interactive login (status={})",
                service,
                post_import_status.status
            );
        }

        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::BrowserSelection,
            state: ProgressState::Started,
            message: None,
        });
        let browser = browser_for_class(provider_class);
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::BrowserSelection,
            state: ProgressState::Succeeded,
            message: Some(match browser {
                InteractiveBrowser::EmbeddedAutomation => {
                    "provider allows embedded-browser login".to_string()
                }
                InteractiveBrowser::RealBrowser => {
                    "provider requires a real browser login".to_string()
                }
            }),
        });

        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::LoginSurface,
            state: ProgressState::Started,
            message: Some("resolving interactive login surface".to_string()),
        });
        let surface = self.runtime.select_login_surface().await?;
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::LoginSurface,
            state: ProgressState::Succeeded,
            message: Some(match surface {
                LoginSurface::LocalDesktop => {
                    "starting interactive login on the local desktop".to_string()
                }
                LoginSurface::RemoteView => {
                    "starting interactive login through the WebUI remote view".to_string()
                }
            }),
        });
        // Interactive-Login-Requests M1: when a durable login gateway is
        // attached, the ad-hoc `acquire_interactively` tail is replaced by
        // *raising* a durable `LoginRequest` and *blocking durably* on it. The
        // surface transports are unchanged (they are driven behind the request);
        // only the ownership/lifetime move to the request. Without a gateway the
        // legacy interactive tail is retained.
        if let Some(gateway) = self.login_gateway.clone() {
            reporter.report(LoginAcquisitionProgress {
                step: AcquisitionStep::LoginSurface,
                state: ProgressState::Started,
                message: Some(format!("raising a durable login request for {service}")),
            });
            let request_id = gateway
                .raise(RaiseLoginRequest {
                    service,
                    profile_path: profile_path.clone(),
                    provider_class,
                    surface,
                    trigger,
                    task_id: self.task_id.clone(),
                    session_id: self.session_id.clone(),
                })
                .await?;
            reporter.report(LoginAcquisitionProgress {
                step: AcquisitionStep::LoginSurface,
                state: ProgressState::Started,
                message: Some(format!(
                    "blocking on login request {request_id} until completion"
                )),
            });
            let outcome = gateway.wait_for_completion(&request_id).await?;
            match outcome {
                LoginWaitOutcome::Completed => {
                    reporter.report(LoginAcquisitionProgress {
                        step: AcquisitionStep::LoginSurface,
                        state: ProgressState::Succeeded,
                        message: Some(format!("login request {request_id} completed")),
                    });
                }
                LoginWaitOutcome::Withdrawn | LoginWaitOutcome::Expired => {
                    reporter.report(LoginAcquisitionProgress {
                        step: AcquisitionStep::LoginSurface,
                        state: ProgressState::Failed,
                        message: Some(format!("login request {request_id} {outcome:?}")),
                    });
                    bail!(
                        "interactive login failed for {service}: login request {request_id} \
                         resolved {outcome:?} without completing"
                    );
                }
            }
        } else {
            let interactive = self
                .runtime
                .acquire_interactively(InteractiveLoginRequest {
                    service,
                    profile_path: profile_path.clone(),
                    provider_class,
                    browser,
                    surface,
                    trigger,
                })
                .await?;
            reporter.report(LoginAcquisitionProgress {
                step: AcquisitionStep::LoginSurface,
                state: if interactive.completed {
                    ProgressState::Succeeded
                } else {
                    ProgressState::Failed
                },
                message: interactive.detail.clone(),
            });
            if !interactive.completed {
                let detail = interactive
                    .detail
                    .unwrap_or_else(|| "interactive login did not complete".to_string());
                bail!("interactive login failed for {service}: {detail}");
            }
        }

        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::FinalStatusCheck,
            state: ProgressState::Started,
            message: Some("re-checking after interactive login".to_string()),
        });
        let final_status = self.runtime.verify_login(service, &profile_path).await?;
        if !final_status.authenticated {
            reporter.report(LoginAcquisitionProgress {
                step: AcquisitionStep::FinalStatusCheck,
                state: ProgressState::Failed,
                message: Some(format!("status={}", final_status.status)),
            });
            bail!(
                "login acquisition did not produce an authenticated {} session (status={})",
                service,
                final_status.status
            );
        }
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::FinalStatusCheck,
            state: ProgressState::Succeeded,
            message: Some("interactive login verified".to_string()),
        });

        Ok(AcquisitionOutcome {
            service,
            profile_path,
            provider_class,
            browser: Some(browser),
            imported: import.imported,
            trigger,
            username: final_status.username,
        })
    }
}

pub fn classify_provider(service: ChatService) -> ProviderLoginClass {
    match service {
        ChatService::Gemini => ProviderLoginClass::OAuthGated,
        ChatService::ChatGpt | ChatService::Claude | ChatService::Grok => {
            ProviderLoginClass::EmbeddedOk
        }
    }
}

pub fn browser_for_class(class: ProviderLoginClass) -> InteractiveBrowser {
    match class {
        ProviderLoginClass::EmbeddedOk => InteractiveBrowser::EmbeddedAutomation,
        ProviderLoginClass::OAuthGated => InteractiveBrowser::RealBrowser,
    }
}

#[derive(Default)]
pub struct DefaultLoginAcquisitionRuntime {
    /// Optional real-Chromium engine directive (`ah ask --browser`). When set,
    /// the login-status/verify checks drive the same real system Chromium the
    /// query uses, so the auth gate reads the managed profile's cookies
    /// natively instead of the Electron browser (which Cloudflare challenges).
    engine: Option<crate::cloud_coding::BrowserEngineDirective>,
}

impl DefaultLoginAcquisitionRuntime {
    pub fn new() -> Self {
        Self { engine: None }
    }

    /// Construct a runtime whose login-status/verify checks use the given
    /// browser engine directive (the same one threaded into the query).
    pub(crate) fn with_engine(engine: Option<crate::cloud_coding::BrowserEngineDirective>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl LoginAcquisitionRuntime for DefaultLoginAcquisitionRuntime {
    async fn verify_login(&self, service: ChatService, profile_path: &Path) -> Result<LoginCheck> {
        let service_name = service.to_string();
        let profile_path = profile_path.to_path_buf();
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            cloud_coding::verify_chat_service_login(service, &profile_path, engine.as_ref())
        })
        .await
        .context("verify login task join failed")?
        .map_err(|error| {
            anyhow!("verify login via Electron RPC failed for {service_name}: {error}")
        })
    }

    async fn survey_browsers(&self) -> Result<BrowserSurvey> {
        tokio::task::spawn_blocking(ah_browser_detect::survey)
            .await
            .context("browser survey task join failed")?
            .map_err(Into::into)
    }

    async fn select_login_surface(&self) -> Result<LoginSurface> {
        #[cfg(target_os = "linux")]
        {
            return Ok(match LinuxLocalDesktopDetector::detect().login_surface() {
                LinuxLoginSurface::LocalDesktop => LoginSurface::LocalDesktop,
                LinuxLoginSurface::RemoteView => LoginSurface::RemoteView,
            });
        }

        #[cfg(not(target_os = "linux"))]
        {
            Ok(LoginSurface::RemoteView)
        }
    }

    async fn import_session(
        &self,
        service: ChatService,
        profile_path: &Path,
        survey: &BrowserSurvey,
    ) -> Result<ImportAttempt> {
        #[cfg(target_os = "linux")]
        {
            let survey = survey.clone();
            let profile_path = profile_path.to_path_buf();
            tokio::task::spawn_blocking(move || {
                import::import_linux_session(service, &profile_path, &survey)
            })
            .await
            .context("browser session import task join failed")?
        }

        #[cfg(target_os = "macos")]
        {
            let survey = survey.clone();
            let profile_path = profile_path.to_path_buf();
            tokio::task::spawn_blocking(move || {
                import::import_macos_session(service, &profile_path, &survey)
            })
            .await
            .context("browser session import task join failed")?
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (service, profile_path);
            // Match the Linux/macOS SessionImporter contract: those platforms
            // report "no importable browser installs found" whenever the
            // effective candidate list — flat-mapped profiles across the
            // surveyed browsers — is empty. A survey that lists a browser but
            // no profiles inside it produces zero candidates and therefore the
            // same reason here. Only when there IS at least one profile to try
            // do we surface the platform-specific "not supported" reason.
            let has_importable_candidates =
                survey.browsers.iter().any(|browser| !browser.profiles.is_empty());
            let reason = if !has_importable_candidates {
                "no importable browser installs found".to_string()
            } else {
                "best-effort browser-session import is not supported on this OS".to_string()
            };
            Ok(ImportAttempt {
                imported: false,
                skipped_reason: Some(reason),
            })
        }
    }

    async fn acquire_interactively(
        &self,
        request: InteractiveLoginRequest,
    ) -> Result<InteractiveLoginResult> {
        // The novnc-backed interactive login flow is Linux-only for now;
        // on macOS/Windows we fail closed until the platform-native
        // interactive-login surface lands (tracked separately).
        #[cfg(not(target_os = "linux"))]
        {
            let _ = request;
            bail!("interactive login is not yet implemented on this platform");
        }
        #[cfg(target_os = "linux")]
        {
            run_login_session_with_profile_dir(
                request.profile_path.clone(),
                login_service_for(request.service),
                login_session_browser_for(request.browser),
                login_session_surface_for(request.surface),
                "127.0.0.1:6080",
                "127.0.0.1:5900",
            )
            .await?;
            Ok(InteractiveLoginResult {
                completed: true,
                detail: Some("interactive login session completed".to_string()),
            })
        }
    }
}

#[cfg(target_os = "linux")]
fn login_service_for(service: ChatService) -> LoginService {
    match service {
        ChatService::ChatGpt => LoginService::Chatgpt,
        ChatService::Claude => LoginService::Claude,
        ChatService::Gemini => LoginService::Gemini,
        ChatService::Grok => LoginService::Grok,
    }
}

#[cfg(target_os = "linux")]
fn login_session_surface_for(surface: LoginSurface) -> LoginSessionSurface {
    match surface {
        LoginSurface::LocalDesktop => LoginSessionSurface::LocalDesktop,
        LoginSurface::RemoteView => LoginSessionSurface::RemoteView,
    }
}

#[cfg(target_os = "linux")]
fn login_session_browser_for(browser: InteractiveBrowser) -> LoginSessionBrowser {
    match browser {
        InteractiveBrowser::EmbeddedAutomation => LoginSessionBrowser::EmbeddedAutomation,
        InteractiveBrowser::RealBrowser => LoginSessionBrowser::RealChromium,
    }
}

#[cfg(test)]
mod tests;
