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
