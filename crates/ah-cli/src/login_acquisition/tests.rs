// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use ah_browser_detect::{BrowserFamily, BrowserId, BrowserSurvey, BrowserSurveyEntry};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct MockRuntime {
    state: Arc<Mutex<MockState>>,
}

struct MockState {
    calls: Vec<String>,
    verify_results: VecDeque<LoginCheck>,
    surface: LoginSurface,
    import_result: ImportAttempt,
    interactive_result: InteractiveLoginResult,
    interactive_requests: Vec<InteractiveLoginRequest>,
}

impl MockRuntime {
    fn new(
        verify_results: Vec<LoginCheck>,
        surface: LoginSurface,
        import_result: ImportAttempt,
        interactive_result: InteractiveLoginResult,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState {
                calls: Vec::new(),
                verify_results: verify_results.into(),
                surface,
                import_result,
                interactive_result,
                interactive_requests: Vec::new(),
            })),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.state.lock().expect("lock").calls.clone()
    }

    fn interactive_requests(&self) -> Vec<InteractiveLoginRequest> {
        self.state.lock().expect("lock").interactive_requests.clone()
    }
}

#[async_trait]
impl LoginAcquisitionRuntime for MockRuntime {
    async fn verify_login(&self, service: ChatService, _profile_path: &Path) -> Result<LoginCheck> {
        let mut state = self.state.lock().expect("lock");
        state.calls.push(format!("verify:{service}"));
        state
            .verify_results
            .pop_front()
            .ok_or_else(|| anyhow!("missing scripted verify result"))
    }

    async fn survey_browsers(&self) -> Result<BrowserSurvey> {
        let mut state = self.state.lock().expect("lock");
        state.calls.push("survey".to_string());
        Ok(BrowserSurvey {
            browsers: Vec::new(),
        })
    }

    async fn select_login_surface(&self) -> Result<LoginSurface> {
        let mut state = self.state.lock().expect("lock");
        state.calls.push("surface".to_string());
        Ok(state.surface)
    }

    async fn import_session(
        &self,
        service: ChatService,
        _profile_path: &Path,
        _survey: &BrowserSurvey,
    ) -> Result<ImportAttempt> {
        let mut state = self.state.lock().expect("lock");
        state.calls.push(format!("import:{service}"));
        Ok(state.import_result.clone())
    }

    async fn acquire_interactively(
        &self,
        request: InteractiveLoginRequest,
    ) -> Result<InteractiveLoginResult> {
        let mut state = self.state.lock().expect("lock");
        state.calls.push(format!(
            "interactive:{:?}:{:?}",
            request.provider_class, request.browser
        ));
        state.interactive_requests.push(request);
        Ok(state.interactive_result.clone())
    }
}

#[derive(Default)]
struct RecordingReporter {
    events: Vec<LoginAcquisitionProgress>,
}

impl ProgressReporter for RecordingReporter {
    fn report(&mut self, progress: LoginAcquisitionProgress) {
        self.events.push(progress);
    }
}

#[test]
fn orchestrator_short_circuits_when_session_is_already_authenticated() {
    let runtime = MockRuntime::new(
        vec![LoginCheck {
            authenticated: true,
            username: Some("existing-user".to_string()),
            status: "authenticated".to_string(),
        }],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("not reached".to_string()),
        },
        InteractiveLoginResult {
            completed: true,
            detail: Some("not reached".to_string()),
        },
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = RecordingReporter::default();

    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Grok,
                    Path::new("/tmp/existing-profile"),
                    LoginAcquisitionTrigger::ManualReauth,
                    false,
                    &mut reporter,
                )
                .await
        })
        .expect("acquisition succeeds");

    assert_eq!(runtime_handle.calls(), vec!["verify:grok"]);
    assert!(runtime_handle.interactive_requests().is_empty());
    assert_eq!(outcome.provider_class, ProviderLoginClass::EmbeddedOk);
    assert_eq!(outcome.browser, None);
    assert!(!outcome.imported);
    assert_eq!(outcome.trigger, LoginAcquisitionTrigger::ManualReauth);
    assert_eq!(outcome.username.as_deref(), Some("existing-user"));
    assert_eq!(
        reporter.events,
        vec![
            LoginAcquisitionProgress {
                step: AcquisitionStep::StatusCheck,
                state: ProgressState::Started,
                message: Some("checking grok".to_string()),
            },
            LoginAcquisitionProgress {
                step: AcquisitionStep::StatusCheck,
                state: ProgressState::Succeeded,
                message: Some("session already authenticated".to_string()),
            },
        ]
    );
}

#[test]
fn orchestrator_sequence_prefers_import_before_interactive_fallback() {
    let runtime = MockRuntime::new(
        vec![
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: true,
                username: Some("alice".to_string()),
                status: "authenticated".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("not implemented".to_string()),
        },
        InteractiveLoginResult {
            completed: true,
            detail: Some("mock interactive login".to_string()),
        },
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let profile_path = PathBuf::from("/tmp/default");

    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Claude,
                    profile_path.clone(),
                    LoginAcquisitionTrigger::SessionExpired,
                    false,
                    &mut NoopProgressReporter,
                )
                .await
        })
        .expect("acquisition succeeds");

    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:claude",
            "survey",
            "import:claude",
            "verify:claude",
            "surface",
            "interactive:EmbeddedOk:EmbeddedAutomation",
            "verify:claude",
        ]
    );
    assert_eq!(outcome.provider_class, ProviderLoginClass::EmbeddedOk);
    assert_eq!(
        outcome.browser,
        Some(InteractiveBrowser::EmbeddedAutomation)
    );
    assert_eq!(outcome.username.as_deref(), Some("alice"));
    assert_eq!(
        runtime_handle.interactive_requests(),
        vec![InteractiveLoginRequest {
            service: ChatService::Claude,
            profile_path,
            provider_class: ProviderLoginClass::EmbeddedOk,
            browser: InteractiveBrowser::EmbeddedAutomation,
            surface: LoginSurface::RemoteView,
            trigger: LoginAcquisitionTrigger::SessionExpired,
        }]
    );
}

#[test]
fn orchestrator_sequence_skips_interactive_when_import_restores_session() {
    let runtime = MockRuntime::new(
        vec![
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: true,
                username: Some("imported-user".to_string()),
                status: "authenticated".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: true,
            skipped_reason: None,
        },
        InteractiveLoginResult {
            completed: true,
            detail: Some("not reached".to_string()),
        },
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);

    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::ChatGpt,
                    Path::new("/tmp/default"),
                    LoginAcquisitionTrigger::InitialAuthentication,
                    false,
                    &mut NoopProgressReporter,
                )
                .await
        })
        .expect("acquisition succeeds");

    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:chatgpt",
            "survey",
            "import:chatgpt",
            "verify:chatgpt",
        ]
    );
    assert_eq!(outcome.browser, None);
    assert!(outcome.imported);
    assert_eq!(outcome.username.as_deref(), Some("imported-user"));
    assert!(runtime_handle.interactive_requests().is_empty());
}

#[test]
fn orchestrator_sequence_routes_oauth_gated_providers_to_real_browser_branch() {
    let runtime = MockRuntime::new(
        vec![
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: true,
                username: Some("google-user".to_string()),
                status: "authenticated".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("cookie import unavailable".to_string()),
        },
        InteractiveLoginResult {
            completed: true,
            detail: Some("mock interactive login".to_string()),
        },
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let profile_path = PathBuf::from("/tmp/default");

    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Gemini,
                    profile_path.clone(),
                    LoginAcquisitionTrigger::ManualReauth,
                    false,
                    &mut NoopProgressReporter,
                )
                .await
        })
        .expect("acquisition succeeds");

    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:gemini",
            "survey",
            "import:gemini",
            "verify:gemini",
            "surface",
            "interactive:OAuthGated:RealBrowser",
            "verify:gemini",
        ]
    );
    assert_eq!(outcome.provider_class, ProviderLoginClass::OAuthGated);
    assert_eq!(outcome.browser, Some(InteractiveBrowser::RealBrowser));
    assert_eq!(
        runtime_handle.interactive_requests(),
        vec![InteractiveLoginRequest {
            service: ChatService::Gemini,
            profile_path,
            provider_class: ProviderLoginClass::OAuthGated,
            browser: InteractiveBrowser::RealBrowser,
            surface: LoginSurface::RemoteView,
            trigger: LoginAcquisitionTrigger::ManualReauth,
        }]
    );
}

#[test]
fn orchestrator_requests_local_desktop_surface_when_runtime_selects_it() {
    let runtime = MockRuntime::new(
        vec![
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: true,
                username: Some("desktop-user".to_string()),
                status: "authenticated".to_string(),
            },
        ],
        LoginSurface::LocalDesktop,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("best effort only".to_string()),
        },
        InteractiveLoginResult {
            completed: true,
            detail: Some("local window completed".to_string()),
        },
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let profile_path = PathBuf::from("/tmp/default");

    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::ChatGpt,
                    profile_path.clone(),
                    LoginAcquisitionTrigger::ManualReauth,
                    false,
                    &mut NoopProgressReporter,
                )
                .await
        })
        .expect("acquisition succeeds");

    assert_eq!(
        outcome.browser,
        Some(InteractiveBrowser::EmbeddedAutomation)
    );
    assert_eq!(
        runtime_handle.interactive_requests(),
        vec![InteractiveLoginRequest {
            service: ChatService::ChatGpt,
            profile_path,
            provider_class: ProviderLoginClass::EmbeddedOk,
            browser: InteractiveBrowser::EmbeddedAutomation,
            surface: LoginSurface::LocalDesktop,
            trigger: LoginAcquisitionTrigger::ManualReauth,
        }]
    );
}

#[test]
fn orchestrator_returns_error_when_interactive_login_does_not_restore_authentication() {
    let runtime = MockRuntime::new(
        vec![
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "still-logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "captcha-blocked".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("best effort only".to_string()),
        },
        InteractiveLoginResult {
            completed: false,
            detail: Some("user closed the window".to_string()),
        },
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = RecordingReporter::default();

    let error = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Claude,
                    Path::new("/tmp/default"),
                    LoginAcquisitionTrigger::SessionExpired,
                    false,
                    &mut reporter,
                )
                .await
        })
        .expect_err("acquisition should fail");

    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:claude",
            "survey",
            "import:claude",
            "verify:claude",
            "surface",
            "interactive:EmbeddedOk:EmbeddedAutomation",
        ]
    );
    assert!(
        error
            .to_string()
            .contains("interactive login failed for claude: user closed the window")
    );
    assert_eq!(
        reporter
            .events
            .iter()
            .map(|event| (event.step, event.state, event.message.clone()))
            .collect::<Vec<_>>(),
        vec![
            (
                AcquisitionStep::StatusCheck,
                ProgressState::Started,
                Some("checking claude".to_string())
            ),
            (
                AcquisitionStep::StatusCheck,
                ProgressState::Skipped,
                Some("status=logged-out".to_string())
            ),
            (AcquisitionStep::BrowserSurvey, ProgressState::Started, None),
            (
                AcquisitionStep::BrowserSurvey,
                ProgressState::Succeeded,
                Some("found 0 browser installs".to_string())
            ),
            (AcquisitionStep::SessionImport, ProgressState::Started, None),
            (
                AcquisitionStep::SessionImport,
                ProgressState::Skipped,
                Some("best effort only".to_string())
            ),
            (
                AcquisitionStep::FinalStatusCheck,
                ProgressState::Started,
                Some("re-checking after import".to_string())
            ),
            (
                AcquisitionStep::FinalStatusCheck,
                ProgressState::Skipped,
                Some("status=still-logged-out".to_string())
            ),
            (
                AcquisitionStep::BrowserSelection,
                ProgressState::Started,
                None
            ),
            (
                AcquisitionStep::BrowserSelection,
                ProgressState::Succeeded,
                Some("provider allows embedded-browser login".to_string())
            ),
            (
                AcquisitionStep::LoginSurface,
                ProgressState::Started,
                Some("resolving interactive login surface".to_string())
            ),
            (
                AcquisitionStep::LoginSurface,
                ProgressState::Succeeded,
                Some("starting interactive login through the WebUI remote view".to_string())
            ),
            (
                AcquisitionStep::LoginSurface,
                ProgressState::Failed,
                Some("user closed the window".to_string())
            ),
        ]
    );
}

#[test]
fn orchestrator_returns_error_when_post_login_verification_still_fails() {
    let runtime = MockRuntime::new(
        vec![
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "still-logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "oauth-callback-missed".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("best effort only".to_string()),
        },
        InteractiveLoginResult {
            completed: true,
            detail: Some("user completed login".to_string()),
        },
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = RecordingReporter::default();

    let error = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Gemini,
                    Path::new("/tmp/default"),
                    LoginAcquisitionTrigger::ManualReauth,
                    false,
                    &mut reporter,
                )
                .await
        })
        .expect_err("acquisition should fail");

    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:gemini",
            "survey",
            "import:gemini",
            "verify:gemini",
            "surface",
            "interactive:OAuthGated:RealBrowser",
            "verify:gemini",
        ]
    );
    assert!(
        error
            .to_string()
            .contains("login acquisition did not produce an authenticated gemini session")
    );
    assert!(
        reporter.events.iter().any(|event| {
            event.step == AcquisitionStep::FinalStatusCheck
                && event.state == ProgressState::Failed
                && event.message.as_deref() == Some("status=oauth-callback-missed")
        }),
        "expected final failed verification event, got {:?}",
        reporter
            .events
            .iter()
            .map(|event| (&event.step, &event.state, &event.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn orchestrator_reports_successful_interactive_login_progress_sequence() {
    let runtime = MockRuntime::new(
        vec![
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "still-logged-out".to_string(),
            },
            LoginCheck {
                authenticated: true,
                username: Some("verified-user".to_string()),
                status: "authenticated".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("best effort only".to_string()),
        },
        InteractiveLoginResult {
            completed: true,
            detail: Some("interactive login session completed".to_string()),
        },
    );
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = RecordingReporter::default();

    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::ChatGpt,
                    Path::new("/tmp/default"),
                    LoginAcquisitionTrigger::InitialAuthentication,
                    false,
                    &mut reporter,
                )
                .await
        })
        .expect("acquisition succeeds");

    assert_eq!(outcome.username.as_deref(), Some("verified-user"));
    assert_eq!(
        reporter
            .events
            .iter()
            .map(|event| (event.step, event.state, event.message.clone()))
            .collect::<Vec<_>>(),
        vec![
            (
                AcquisitionStep::StatusCheck,
                ProgressState::Started,
                Some("checking chatgpt".to_string())
            ),
            (
                AcquisitionStep::StatusCheck,
                ProgressState::Skipped,
                Some("status=logged-out".to_string())
            ),
            (AcquisitionStep::BrowserSurvey, ProgressState::Started, None),
            (
                AcquisitionStep::BrowserSurvey,
                ProgressState::Succeeded,
                Some("found 0 browser installs".to_string())
            ),
            (AcquisitionStep::SessionImport, ProgressState::Started, None),
            (
                AcquisitionStep::SessionImport,
                ProgressState::Skipped,
                Some("best effort only".to_string())
            ),
            (
                AcquisitionStep::FinalStatusCheck,
                ProgressState::Started,
                Some("re-checking after import".to_string())
            ),
            (
                AcquisitionStep::FinalStatusCheck,
                ProgressState::Skipped,
                Some("status=still-logged-out".to_string())
            ),
            (
                AcquisitionStep::BrowserSelection,
                ProgressState::Started,
                None
            ),
            (
                AcquisitionStep::BrowserSelection,
                ProgressState::Succeeded,
                Some("provider allows embedded-browser login".to_string())
            ),
            (
                AcquisitionStep::LoginSurface,
                ProgressState::Started,
                Some("resolving interactive login surface".to_string())
            ),
            (
                AcquisitionStep::LoginSurface,
                ProgressState::Succeeded,
                Some("starting interactive login through the WebUI remote view".to_string())
            ),
            (
                AcquisitionStep::LoginSurface,
                ProgressState::Succeeded,
                Some("interactive login session completed".to_string())
            ),
            (
                AcquisitionStep::FinalStatusCheck,
                ProgressState::Started,
                Some("re-checking after interactive login".to_string())
            ),
            (
                AcquisitionStep::FinalStatusCheck,
                ProgressState::Succeeded,
                Some("interactive login verified".to_string())
            ),
        ]
    );
}

#[test]
fn orchestrator_uses_default_error_detail_when_interactive_login_returns_none() {
    let runtime = MockRuntime::new(
        vec![
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            LoginCheck {
                authenticated: false,
                username: None,
                status: "still-logged-out".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("best effort only".to_string()),
        },
        InteractiveLoginResult {
            completed: false,
            detail: None,
        },
    );
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = RecordingReporter::default();

    let error = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Claude,
                    Path::new("/tmp/default"),
                    LoginAcquisitionTrigger::SessionExpired,
                    false,
                    &mut reporter,
                )
                .await
        })
        .expect_err("acquisition should fail");

    assert!(
        error
            .to_string()
            .contains("interactive login failed for claude: interactive login did not complete")
    );
    assert!(
        reporter.events.iter().any(|event| {
            event.step == AcquisitionStep::LoginSurface
                && event.state == ProgressState::Failed
                && event.message.is_none()
        }),
        "expected failed surface event with no detail, got {:?}",
        reporter.events
    );
}

#[test]
fn default_runtime_import_session_reports_empty_survey_reason() {
    let runtime = DefaultLoginAcquisitionRuntime::new();

    let result = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            runtime
                .import_session(
                    ChatService::ChatGpt,
                    Path::new("/tmp/default"),
                    &BrowserSurvey {
                        browsers: Vec::new(),
                    },
                )
                .await
        })
        .expect("import decision succeeds");

    assert_eq!(
        result,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("no importable browser installs found".to_string()),
        }
    );
}

#[test]
fn default_runtime_import_session_reports_deferred_backend_for_non_empty_survey() {
    let runtime = DefaultLoginAcquisitionRuntime::new();

    let result = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            runtime
                .import_session(
                    ChatService::Claude,
                    Path::new("/tmp/default"),
                    &BrowserSurvey {
                        browsers: vec![BrowserSurveyEntry {
                            id: BrowserId::Chrome,
                            family: BrowserFamily::Chromium,
                            display_name: "Google Chrome".to_string(),
                            binary_path: PathBuf::from("/usr/bin/google-chrome"),
                            version: "126.0".to_string(),
                            is_default: true,
                            profiles: Vec::new(),
                        }],
                    },
                )
                .await
        })
        .expect("import decision succeeds");

    assert_eq!(
        result,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("no importable browser installs found".to_string()),
        }
    );
}

#[cfg(target_os = "linux")]
#[test]
fn login_session_browser_mapping_covers_real_browser_runtime_branch() {
    assert_eq!(
        login_session_browser_for(InteractiveBrowser::EmbeddedAutomation),
        LoginSessionBrowser::EmbeddedAutomation
    );
    assert_eq!(
        login_session_browser_for(InteractiveBrowser::RealBrowser),
        LoginSessionBrowser::RealChromium
    );
}
