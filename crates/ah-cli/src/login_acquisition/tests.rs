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

/// Mock durable-login gateway (Interactive-Login-Requests M1): records the
/// requests it was asked to raise and returns a scripted terminal outcome from
/// the durable wait, so the orchestrator's raise-and-block path is exercised
/// without a real REST server or browser surface. Mocks ONLY the durable
/// request/wait boundary; the orchestrator sequence under test runs for real.
#[derive(Clone)]
struct MockLoginGateway {
    state: Arc<Mutex<MockGatewayState>>,
}

struct MockGatewayState {
    raised: Vec<RaiseLoginRequest>,
    next_id: u64,
    wait_outcome: LoginWaitOutcome,
}

impl MockLoginGateway {
    fn new(wait_outcome: LoginWaitOutcome) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockGatewayState {
                raised: Vec::new(),
                next_id: 1,
                wait_outcome,
            })),
        }
    }

    fn raised(&self) -> Vec<RaiseLoginRequest> {
        self.state.lock().expect("lock").raised.clone()
    }
}

#[async_trait]
impl crate::login_acquisition::LoginRequestGateway for MockLoginGateway {
    async fn raise(&self, request: RaiseLoginRequest) -> Result<String> {
        let mut state = self.state.lock().expect("lock");
        let id = state.next_id;
        state.next_id += 1;
        state.raised.push(request);
        Ok(id.to_string())
    }

    async fn wait_for_completion(&self, _request_id: &str) -> Result<LoginWaitOutcome> {
        Ok(self.state.lock().expect("lock").wait_outcome.clone())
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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
#[serial_test::parallel(env)]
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

/// test_ensure_authenticated_raises_login_request_on_fallback
///
/// When the fast path (StatusCheck → BrowserSurvey → SessionImport →
/// FinalStatusCheck) does NOT restore a session and a durable login gateway is
/// attached, `ensure_authenticated` raises a `LoginRequest` and blocks on the
/// durable wait instead of driving the ad-hoc `acquire_interactively` tail. The
/// provider/status boundary is mocked (per Designing-Automated-Tests.md); the
/// orchestrator sequence and the raise-and-block path run for real.
#[test]
#[serial_test::parallel(env)]
fn test_ensure_authenticated_raises_login_request_on_fallback() {
    let runtime = MockRuntime::new(
        vec![
            // Initial status: logged out.
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            // Post-import status: still logged out (fast path did not restore).
            LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            },
            // Final status after the durable login request completes: authenticated.
            LoginCheck {
                authenticated: true,
                username: Some("alice".to_string()),
                status: "authenticated".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("no importable session".to_string()),
        },
        // If the legacy interactive tail were driven this would "succeed" — the
        // test asserts it is NOT reached.
        InteractiveLoginResult {
            completed: true,
            detail: Some("legacy tail must not run".to_string()),
        },
    );
    let runtime_handle = runtime.clone();
    let gateway = MockLoginGateway::new(LoginWaitOutcome::Completed);
    let gateway_handle = gateway.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime)
        .with_login_gateway(Arc::new(gateway))
        .with_owner(Some("task-42".to_string()), Some("session-42".to_string()));

    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Gemini,
                    PathBuf::from("/tmp/managed-profile"),
                    LoginAcquisitionTrigger::SessionExpired,
                    false,
                    &mut NoopProgressReporter,
                )
                .await
        })
        .expect("acquisition succeeds after login request completes");

    // The interactive tail was NOT driven — the durable gateway path was used.
    assert!(
        runtime_handle.interactive_requests().is_empty(),
        "the ad-hoc interactive tail must not run when a login gateway is attached"
    );
    assert!(
        !runtime_handle.calls().iter().any(|c| c.starts_with("interactive:")),
        "acquire_interactively must not be called; got {:?}",
        runtime_handle.calls()
    );

    // Exactly one LoginRequest was raised, for the right provider/profile, linked
    // to the owning task/session.
    let raised = gateway_handle.raised();
    assert_eq!(raised.len(), 1, "exactly one login request raised");
    assert_eq!(raised[0].service, ChatService::Gemini);
    assert_eq!(
        raised[0].profile_path,
        PathBuf::from("/tmp/managed-profile")
    );
    assert_eq!(raised[0].task_id.as_deref(), Some("task-42"));
    assert_eq!(raised[0].session_id.as_deref(), Some("session-42"));

    // The final re-check (after the durable completion) restored the session.
    assert_eq!(outcome.username.as_deref(), Some("alice"));
    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:gemini",
            "survey",
            "import:gemini",
            "verify:gemini",
            "surface",
            "verify:gemini",
        ],
        "fast path runs, surface is resolved, then a single final re-check"
    );
}

/// A withdrawn/expired durable login request fails cleanly (no retry, no legacy
/// interactive tail).
#[test]
#[serial_test::parallel(env)]
fn ensure_authenticated_fails_cleanly_when_login_request_is_withdrawn() {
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
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("no importable session".to_string()),
        },
        InteractiveLoginResult {
            completed: true,
            detail: None,
        },
    );
    let gateway = MockLoginGateway::new(LoginWaitOutcome::Withdrawn);
    let orchestrator =
        LoginAcquisitionOrchestrator::new(runtime).with_login_gateway(Arc::new(gateway));

    let error = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Gemini,
                    PathBuf::from("/tmp/managed-profile"),
                    LoginAcquisitionTrigger::SessionExpired,
                    false,
                    &mut NoopProgressReporter,
                )
                .await
        })
        .expect_err("acquisition fails when the login request is withdrawn");

    assert!(
        error.to_string().contains("Withdrawn"),
        "error surfaces the withdrawn terminal state: {error}"
    );
}

/// e2e_ah_ask_blocks_on_login_request_and_retries
///
/// A task-less `ah ask` hitting an authentication error raises a `LoginRequest`,
/// blocks on it durably, and retries the provider query exactly once when the
/// request completes. The provider is mocked (fails with an auth error on the
/// first call, succeeds on the retry after completion); the durable
/// raise-block-retry loop under test runs for real.
#[test]
#[serial_test::parallel(env)]
fn e2e_ah_ask_blocks_on_login_request_and_retries() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let gateway = MockLoginGateway::new(LoginWaitOutcome::Completed);
    let gateway_handle = gateway.clone();
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let calls_handle = provider_calls.clone();

    let request = RaiseLoginRequest {
        service: ChatService::Gemini,
        profile_path: PathBuf::from("/tmp/managed-profile"),
        provider_class: ProviderLoginClass::OAuthGated,
        surface: LoginSurface::RemoteView,
        trigger: LoginAcquisitionTrigger::SessionExpired,
        task_id: None,
        session_id: None,
    };

    let result: Result<String> = tokio::runtime::Runtime::new().expect("runtime").block_on(async {
        crate::login_acquisition::block_on_login_and_retry(
            &gateway,
            request,
            |e| e.to_string().contains("Not authenticated"),
            || {
                let calls = provider_calls.clone();
                async move {
                    // First call: not authenticated. After the login request
                    // completes, the retry succeeds.
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Err(anyhow!("Not authenticated: gemini session missing"))
                    } else {
                        Ok("assistant reply after login".to_string())
                    }
                }
            },
        )
        .await
    });

    // The provider query was retried once after the durable login completed and
    // the second attempt succeeded.
    assert_eq!(
        calls_handle.load(Ordering::SeqCst),
        2,
        "provider is called once (auth error), then retried exactly once after completion"
    );
    assert_eq!(
        result.expect("retry succeeds"),
        "assistant reply after login"
    );

    // Exactly one durable login request was raised for the blocked query (a
    // task-less request: no task/session linkage).
    let raised = gateway_handle.raised();
    assert_eq!(raised.len(), 1, "exactly one login request raised");
    assert_eq!(raised[0].service, ChatService::Gemini);
    assert!(raised[0].task_id.is_none(), "task-less ah ask");
    assert!(raised[0].session_id.is_none(), "task-less ah ask");
}

/// A task-less `ah ask` whose login request is withdrawn does not retry and
/// fails cleanly.
#[test]
#[serial_test::parallel(env)]
fn ah_ask_login_request_withdrawn_fails_without_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let gateway = MockLoginGateway::new(LoginWaitOutcome::Withdrawn);
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let calls_handle = provider_calls.clone();

    let request = RaiseLoginRequest {
        service: ChatService::Gemini,
        profile_path: PathBuf::from("/tmp/managed-profile"),
        provider_class: ProviderLoginClass::OAuthGated,
        surface: LoginSurface::RemoteView,
        trigger: LoginAcquisitionTrigger::SessionExpired,
        task_id: None,
        session_id: None,
    };

    let result: Result<String> = tokio::runtime::Runtime::new().expect("runtime").block_on(async {
        crate::login_acquisition::block_on_login_and_retry(
            &gateway,
            request,
            |e| e.to_string().contains("Not authenticated"),
            || {
                let calls = provider_calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err::<String, _>(anyhow!("Not authenticated"))
                }
            },
        )
        .await
    });

    assert!(result.is_err(), "withdrawn login request fails the query");
    assert_eq!(
        calls_handle.load(Ordering::SeqCst),
        1,
        "no retry when the login request is withdrawn"
    );
}

#[cfg(target_os = "linux")]
#[test]
#[serial_test::parallel(env)]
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

/// A scripted unattended email sign-in (`UnattendedEmailLogin`): records the
/// calls and returns a fixed attempt. Mocks ONLY the email-login boundary,
/// whose own behaviour is covered end to end in
/// `crates/ah-cli/tests/claude_email_login_m23.rs`; the orchestrator's
/// sequencing around it runs for real.
struct ScriptedEmailLogin {
    attempt: EmailLoginAttempt,
    calls: Mutex<Vec<(ChatService, bool)>>,
}

#[async_trait]
impl UnattendedEmailLogin for ScriptedEmailLogin {
    async fn attempt(
        &self,
        service: ChatService,
        _profile_path: &Path,
        non_interactive: bool,
    ) -> Result<EmailLoginAttempt> {
        self.calls.lock().expect("lock").push((service, non_interactive));
        Ok(self.attempt.clone())
    }
}

fn logged_out() -> LoginCheck {
    LoginCheck {
        authenticated: false,
        username: None,
        status: "logged-out".to_string(),
    }
}

fn signed_in() -> LoginCheck {
    LoginCheck {
        authenticated: true,
        username: Some("alice".to_string()),
        status: "authenticated".to_string(),
    }
}

fn runtime_with(verify_results: Vec<LoginCheck>) -> MockRuntime {
    MockRuntime::new(
        verify_results,
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("nothing to import".to_string()),
        },
        InteractiveLoginResult {
            completed: true,
            detail: Some("mock interactive login".to_string()),
        },
    )
}

fn run_with_email_login(
    runtime: MockRuntime,
    email_login: Arc<ScriptedEmailLogin>,
    non_interactive: bool,
    reporter: &mut RecordingReporter,
) -> Result<AcquisitionOutcome> {
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime).with_email_login(email_login);
    tokio::runtime::Runtime::new().expect("runtime").block_on(async {
        orchestrator
            .ensure_authenticated(
                ChatService::Claude,
                PathBuf::from("/tmp/claude-work"),
                LoginAcquisitionTrigger::SessionExpired,
                non_interactive,
                reporter,
            )
            .await
    })
}

/// The email sign-in runs after the import and before the interactive
/// surface; once the runtime's own check agrees, no surface is opened, and
/// it runs under `--non-interactive` too (it needs nobody).
#[test]
#[serial_test::parallel(env)]
fn orchestrator_tries_email_login_before_interactive_fallback() {
    for non_interactive in [false, true] {
        let runtime = runtime_with(vec![logged_out(), logged_out(), signed_in()]);
        let handle = runtime.clone();
        let email_login = Arc::new(ScriptedEmailLogin {
            attempt: EmailLoginAttempt::Completed {
                detail: "signed in through the login-mailbox channel".to_string(),
            },
            calls: Mutex::default(),
        });
        let mut reporter = RecordingReporter::default();
        let outcome = run_with_email_login(
            runtime,
            Arc::clone(&email_login),
            non_interactive,
            &mut reporter,
        )
        .expect("the email sign-in restores the session");
        assert_eq!(
            handle.calls(),
            [
                "verify:claude",
                "survey",
                "import:claude",
                "verify:claude",
                "verify:claude"
            ],
            "no interactive surface"
        );
        assert_eq!(
            *email_login.calls.lock().unwrap(),
            [(ChatService::Claude, non_interactive)]
        );
        assert_eq!(outcome.browser, None);
        assert_eq!(outcome.username.as_deref(), Some("alice"));
        assert!(
            reporter
                .events
                .iter()
                .any(|e| e.step == AcquisitionStep::EmailLogin
                    && e.state == ProgressState::Succeeded)
        );
    }
}

/// A failed, inapplicable or unverified email sign-in falls through to the
/// interactive login (and, under `--non-interactive`, to its refusal).
#[test]
#[serial_test::parallel(env)]
fn orchestrator_falls_through_when_email_login_does_not_sign_in() {
    for (attempt, verify_after_email) in [
        (
            EmailLoginAttempt::Failed {
                code: "no-login-mail".to_string(),
                detail: "no sign-in mail arrived".to_string(),
            },
            false,
        ),
        (
            EmailLoginAttempt::NotApplicable("no Claude account is bound".to_string()),
            false,
        ),
        (
            EmailLoginAttempt::Completed {
                detail: "the driver says so".to_string(),
            },
            true,
        ),
    ] {
        let mut verify = vec![logged_out(), logged_out()];
        if verify_after_email {
            // The runtime's own check does not agree with the driver.
            verify.push(logged_out());
        }
        verify.push(signed_in());
        let runtime = runtime_with(verify);
        let handle = runtime.clone();
        let email_login = Arc::new(ScriptedEmailLogin {
            attempt: attempt.clone(),
            calls: Mutex::default(),
        });
        let mut reporter = RecordingReporter::default();
        let outcome = run_with_email_login(runtime, email_login, false, &mut reporter)
            .expect("the interactive login completes");
        assert_eq!(
            outcome.browser,
            Some(InteractiveBrowser::EmbeddedAutomation),
            "{attempt:?}"
        );
        assert!(
            handle.calls().iter().any(|c| c.starts_with("interactive:")),
            "{attempt:?}"
        );
    }

    // Under --non-interactive a failed email sign-in ends in the refusal.
    let runtime = runtime_with(vec![logged_out(), logged_out()]);
    let email_login = Arc::new(ScriptedEmailLogin {
        attempt: EmailLoginAttempt::Failed {
            code: "step-up-required".to_string(),
            detail: "a human check".to_string(),
        },
        calls: Mutex::default(),
    });
    let mut reporter = RecordingReporter::default();
    let error = run_with_email_login(runtime, email_login, true, &mut reporter)
        .expect_err("non-interactive refusal");
    assert!(error.to_string().contains("not_authenticated"), "{error}");
    assert!(
        reporter.events.iter().any(|e| e.step == AcquisitionStep::EmailLogin
            && e.state == ProgressState::Failed
            && e.message.as_deref().is_some_and(|m| m.starts_with("step-up-required")))
    );
}
