// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform login-acquisition orchestration.
//!
//! Reuses the Electron `verifyLogin` adapter path for status checks and, on
//! Linux/macOS, best-effort browser-session import before interactive fallback.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod import;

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
    BrowserSelection,
    LoginSurface,
    FinalStatusCheck,
    RaisingLoginRequest,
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
            AcquisitionStep::BrowserSelection => "browser",
            AcquisitionStep::LoginSurface => "surface",
            AcquisitionStep::FinalStatusCheck => "verify",
            AcquisitionStep::RaisingLoginRequest => "raise-request",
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

/// Outcome of [`LoginAcquisitionOrchestrator::ensure_authenticated`].
///
/// The fast path (StatusCheck → BrowserSurvey → SessionImport → FinalStatusCheck)
/// returns `Authenticated` when any step recovers an authenticated session.
/// When the fast path fails, `LoginRequestRaised` is returned carrying the
/// opaque request id — the caller is responsible for waiting (long-poll or
/// session park) until the request completes, then retrying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureAuthOutcome {
    /// The fast path produced an authenticated session.
    Authenticated(AcquisitionOutcome),
    /// The fast path failed; a LoginRequest has been raised with this id.
    /// The caller must wait for it to complete before retrying.
    LoginRequestRaised(String),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn expected_session_domains(service: ChatService) -> &'static [&'static str] {
    import::expected_session_domains(service)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn has_valid_imported_session(cookies: &[Cookie], service: ChatService) -> bool {
    import::has_valid_session_cookie(cookies, import::session_spec(service))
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
    /// Raise a durable LoginRequest record and return its opaque id.
    ///
    /// Called by [`LoginAcquisitionOrchestrator::ensure_authenticated`] when
    /// the fast path (status-check → import → re-verify) fails to recover an
    /// authenticated session. The caller then waits via
    /// [`LoginAcquisitionRuntime::poll_login_request_until_done`] or parks a
    /// Session on `LoginRequired` before retrying.
    async fn raise_login_request(
        &self,
        service: ChatService,
        profile_path: &Path,
        trigger: LoginAcquisitionTrigger,
        surface: LoginSurface,
    ) -> Result<String>;

    /// Long-poll the LoginRequest identified by `request_id` until it reaches
    /// a terminal state (`Completed`, `Expired`, or `Withdrawn`). Returns `Ok`
    /// only for `Completed`; returns `Err` for `Expired`/`Withdrawn` or
    /// timeout.
    async fn poll_login_request_until_done(
        &self,
        request_id: &str,
        timeout: std::time::Duration,
    ) -> Result<()>;

    /// Legacy interactive fallback — superseded by `raise_login_request` in
    /// M1 but kept for custom runtimes that still implement the old path.
    ///
    /// No longer called by `ensure_authenticated`. May be removed in a future
    /// milestone once all custom runtimes have migrated.
    async fn acquire_interactively(
        &self,
        request: InteractiveLoginRequest,
    ) -> Result<InteractiveLoginResult>;
}

pub struct LoginAcquisitionOrchestrator<R> {
    runtime: R,
}

impl<R> LoginAcquisitionOrchestrator<R> {
    pub fn new(runtime: R) -> Self {
        Self { runtime }
    }
}

impl<R> LoginAcquisitionOrchestrator<R>
where
    R: LoginAcquisitionRuntime,
{
    /// Run the acquisition fast path (StatusCheck → BrowserSurvey →
    /// SessionImport → FinalStatusCheck). If any step recovers an authenticated
    /// session, returns `EnsureAuthOutcome::Authenticated`. Otherwise raises a
    /// durable LoginRequest and returns `EnsureAuthOutcome::LoginRequestRaised`.
    ///
    /// The interactive fallback (`acquire_interactively`) is **no longer called
    /// here** (M1). Callers that receive `LoginRequestRaised` should either:
    /// - park a `Session` via `Session::await_login` and wait for `deliver`
    ///   (task-backed path), or
    /// - long-poll via `poll_login_request_until_done` and retry (task-less path).
    pub async fn ensure_authenticated(
        &self,
        service: ChatService,
        profile_path: impl Into<PathBuf>,
        trigger: LoginAcquisitionTrigger,
        reporter: &mut dyn ProgressReporter,
    ) -> Result<EnsureAuthOutcome> {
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
            return Ok(EnsureAuthOutcome::Authenticated(AcquisitionOutcome {
                service,
                profile_path,
                provider_class,
                browser: None,
                imported: false,
                trigger,
                username: status.username,
            }));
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
            return Ok(EnsureAuthOutcome::Authenticated(AcquisitionOutcome {
                service,
                profile_path,
                provider_class,
                browser: None,
                imported: import.imported,
                trigger,
                username: post_import_status.username,
            }));
        }
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::FinalStatusCheck,
            state: ProgressState::Skipped,
            message: Some(format!("status={}", post_import_status.status)),
        });

        // Fast path exhausted — raise a durable LoginRequest.
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::RaisingLoginRequest,
            state: ProgressState::Started,
            message: Some(format!("raising login request for {service}")),
        });
        let surface = self.runtime.select_login_surface().await?;
        let request_id = self
            .runtime
            .raise_login_request(service, &profile_path, trigger, surface)
            .await?;
        reporter.report(LoginAcquisitionProgress {
            step: AcquisitionStep::RaisingLoginRequest,
            state: ProgressState::Succeeded,
            message: Some(format!(
                "login request {request_id} raised; awaiting user interaction"
            )),
        });

        Ok(EnsureAuthOutcome::LoginRequestRaised(request_id))
    }

    /// Long-poll the LoginRequest identified by `request_id` until it reaches
    /// `Completed`, delegating to the runtime. Returns `Err` on `Expired`,
    /// `Withdrawn`, or timeout.
    pub async fn poll_login_request_until_done(
        &self,
        request_id: &str,
        timeout: std::time::Duration,
    ) -> Result<()> {
        self.runtime.poll_login_request_until_done(request_id, timeout).await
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
pub struct DefaultLoginAcquisitionRuntime;

impl DefaultLoginAcquisitionRuntime {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl LoginAcquisitionRuntime for DefaultLoginAcquisitionRuntime {
    async fn verify_login(&self, service: ChatService, profile_path: &Path) -> Result<LoginCheck> {
        let service_name = service.to_string();
        let profile_path = profile_path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            cloud_coding::verify_chat_service_login(service, &profile_path)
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
            let reason = if survey.browsers.is_empty() {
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

    async fn raise_login_request(
        &self,
        service: ChatService,
        profile_path: &Path,
        _trigger: LoginAcquisitionTrigger,
        _surface: LoginSurface,
    ) -> Result<String> {
        use ah_rest_api_contract::CreateLoginRequest;

        let base_url = crate::rest_cli::discover_local_daemon_rest_base_url()
            .context("resolving local daemon URL for raise_login_request")?;
        let url = format!("{base_url}/api/v1/login-requests");
        let body = CreateLoginRequest {
            provider: service.to_string(),
            task_id: None,
            session_id: None,
            profile_path: profile_path.to_string_lossy().into_owned(),
            expires_at: None,
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .context("building HTTP client for raise_login_request")?;
        let resp = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .context("POST /api/v1/login-requests")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("POST /api/v1/login-requests returned {status}: {text}");
        }
        let created: ah_rest_api_contract::CreateLoginResponse =
            resp.json().await.context("decoding CreateLoginResponse")?;
        Ok(created.id)
    }

    async fn poll_login_request_until_done(
        &self,
        request_id: &str,
        timeout: std::time::Duration,
    ) -> Result<()> {
        use ah_rest_api_contract::LoginStatus;

        let base_url = crate::rest_cli::discover_local_daemon_rest_base_url()
            .context("resolving local daemon URL for poll_login_request_until_done")?;
        let url = format!("{base_url}/api/v1/login-requests/{request_id}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .context("building HTTP client for poll_login_request_until_done")?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let resp = client.get(&url).send().await.context("GET /api/v1/login-requests/{id}")?;
            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                bail!("GET /api/v1/login-requests/{request_id} returned {status}: {text}");
            }
            let lr: ah_rest_api_contract::LoginRequestResponse =
                resp.json().await.context("decoding LoginRequestResponse")?;
            match lr.status {
                LoginStatus::Completed => return Ok(()),
                LoginStatus::Expired => bail!("login request {request_id} expired"),
                LoginStatus::Withdrawn => bail!("login request {request_id} was withdrawn"),
                LoginStatus::Pending => {}
            }
            if tokio::time::Instant::now() >= deadline {
                bail!("timed out waiting for login request {request_id} to complete");
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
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
                None,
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
