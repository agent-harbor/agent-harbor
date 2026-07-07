// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use ah_browser_detect::{BrowserFamily, BrowserId, BrowserSurvey, BrowserSurveyEntry};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Records a request raised via [`LoginAcquisitionRuntime::raise_login_request`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct RaisedLoginRequest {
    service: ChatService,
    profile_path: PathBuf,
    trigger: LoginAcquisitionTrigger,
    surface: LoginSurface,
}

#[derive(Clone)]
struct MockRuntime {
    state: Arc<Mutex<MockState>>,
}

struct MockState {
    calls: Vec<String>,
    verify_results: VecDeque<LoginCheck>,
    surface: LoginSurface,
    import_result: ImportAttempt,
    /// The id returned by `raise_login_request`.
    request_id: String,
    /// The terminal outcome the mock long-poll reports for `request_id`:
    /// `Ok(())` for Completed, `Err(..)` for Expired/Withdrawn/timeout.
    poll_result: Result<(), String>,
    /// Requests raised via `raise_login_request`, in order.
    raised_requests: Vec<RaisedLoginRequest>,
    /// Ids passed to `poll_login_request_until_done`, in order.
    polled_ids: Vec<String>,
}

impl MockRuntime {
    fn new(
        verify_results: Vec<LoginCheck>,
        surface: LoginSurface,
        import_result: ImportAttempt,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState {
                calls: Vec::new(),
                verify_results: verify_results.into(),
                surface,
                import_result,
                request_id: "login-req-mock".to_string(),
                poll_result: Ok(()),
                raised_requests: Vec::new(),
                polled_ids: Vec::new(),
            })),
        }
    }

    fn with_request_id(self, request_id: impl Into<String>) -> Self {
        self.state.lock().expect("lock").request_id = request_id.into();
        self
    }

    fn with_poll_result(self, result: Result<(), String>) -> Self {
        self.state.lock().expect("lock").poll_result = result;
        self
    }

    fn calls(&self) -> Vec<String> {
        self.state.lock().expect("lock").calls.clone()
    }

    fn raised_requests(&self) -> Vec<RaisedLoginRequest> {
        self.state.lock().expect("lock").raised_requests.clone()
    }

    fn polled_ids(&self) -> Vec<String> {
        self.state.lock().expect("lock").polled_ids.clone()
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

    async fn raise_login_request(
        &self,
        service: ChatService,
        profile_path: &Path,
        trigger: LoginAcquisitionTrigger,
        surface: LoginSurface,
    ) -> Result<String> {
        let mut state = self.state.lock().expect("lock");
        state.calls.push(format!("raise:{service}"));
        state.raised_requests.push(RaisedLoginRequest {
            service,
            profile_path: profile_path.to_path_buf(),
            trigger,
            surface,
        });
        Ok(state.request_id.clone())
    }

    async fn poll_login_request_until_done(
        &self,
        request_id: &str,
        _timeout: std::time::Duration,
    ) -> Result<()> {
        let mut state = self.state.lock().expect("lock");
        state.calls.push(format!("poll:{request_id}"));
        state.polled_ids.push(request_id.to_string());
        state.poll_result.clone().map_err(|detail| anyhow!(detail))
    }

    async fn acquire_interactively(
        &self,
        _request: InteractiveLoginRequest,
    ) -> Result<InteractiveLoginResult> {
        // M1 no longer drives the interactive tail from `ensure_authenticated`;
        // this legacy hook must never be called by the orchestrator. If a test
        // does reach it, fail loudly.
        let mut state = self.state.lock().expect("lock");
        state.calls.push("interactive:UNEXPECTED".to_string());
        bail!("acquire_interactively must not be called by ensure_authenticated in M1")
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

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Runtime::new().expect("runtime").block_on(fut)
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
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = RecordingReporter::default();

    let outcome = block_on(orchestrator.ensure_authenticated(
        ChatService::Grok,
        Path::new("/tmp/existing-profile"),
        LoginAcquisitionTrigger::ManualReauth,
        &mut reporter,
    ))
    .expect("acquisition succeeds");

    assert_eq!(runtime_handle.calls(), vec!["verify:grok"]);
    assert!(runtime_handle.raised_requests().is_empty());
    match outcome {
        EnsureAuthOutcome::Authenticated(acq) => {
            assert_eq!(acq.provider_class, ProviderLoginClass::EmbeddedOk);
            assert_eq!(acq.browser, None);
            assert!(!acq.imported);
            assert_eq!(acq.trigger, LoginAcquisitionTrigger::ManualReauth);
            assert_eq!(acq.username.as_deref(), Some("existing-user"));
        }
        other => panic!("expected Authenticated, got {other:?}"),
    }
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
fn orchestrator_skips_login_request_when_import_restores_session() {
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
    );
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);

    let outcome = block_on(orchestrator.ensure_authenticated(
        ChatService::ChatGpt,
        Path::new("/tmp/default"),
        LoginAcquisitionTrigger::InitialAuthentication,
        &mut NoopProgressReporter,
    ))
    .expect("acquisition succeeds");

    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:chatgpt",
            "survey",
            "import:chatgpt",
            "verify:chatgpt"
        ]
    );
    match outcome {
        EnsureAuthOutcome::Authenticated(acq) => {
            assert_eq!(acq.browser, None);
            assert!(acq.imported);
            assert_eq!(acq.username.as_deref(), Some("imported-user"));
        }
        other => panic!("expected Authenticated, got {other:?}"),
    }
    assert!(runtime_handle.raised_requests().is_empty());
}

/// M1 Verification: `test_ensure_authenticated_raises_login_request_on_fallback`
///
/// When the fast path (StatusCheck → BrowserSurvey → SessionImport →
/// FinalStatusCheck) fails to recover an authenticated session, the
/// orchestrator RAISES a durable `LoginRequest` (via `raise_login_request`)
/// and returns `EnsureAuthOutcome::LoginRequestRaised(id)` — it does NOT drive
/// the interactive `acquire_interactively` tail.
#[test]
fn test_ensure_authenticated_raises_login_request_on_fallback() {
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
            skipped_reason: Some("cookie import unavailable".to_string()),
        },
    )
    .with_request_id("login-req-42");
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let profile_path = PathBuf::from("/tmp/default");

    let outcome = block_on(orchestrator.ensure_authenticated(
        ChatService::Claude,
        profile_path.clone(),
        LoginAcquisitionTrigger::SessionExpired,
        &mut NoopProgressReporter,
    ))
    .expect("acquisition raises a login request");

    // Fast path ran, then a LoginRequest was raised (never `acquire_interactively`).
    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:claude",
            "survey",
            "import:claude",
            "verify:claude",
            "surface",
            "raise:claude",
        ]
    );
    assert_eq!(
        outcome,
        EnsureAuthOutcome::LoginRequestRaised("login-req-42".to_string())
    );
    assert_eq!(
        runtime_handle.raised_requests(),
        vec![RaisedLoginRequest {
            service: ChatService::Claude,
            profile_path,
            trigger: LoginAcquisitionTrigger::SessionExpired,
            surface: LoginSurface::RemoteView,
        }]
    );
}

/// OAuth-gated providers (Gemini) also raise a LoginRequest on fallback,
/// carrying the runtime-selected surface.
#[test]
fn orchestrator_raises_login_request_for_oauth_gated_provider() {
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
        LoginSurface::LocalDesktop,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("cookie import unavailable".to_string()),
        },
    )
    .with_request_id("login-req-oauth");
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let profile_path = PathBuf::from("/tmp/default");

    let outcome = block_on(orchestrator.ensure_authenticated(
        ChatService::Gemini,
        profile_path.clone(),
        LoginAcquisitionTrigger::ManualReauth,
        &mut NoopProgressReporter,
    ))
    .expect("acquisition raises a login request");

    assert_eq!(
        outcome,
        EnsureAuthOutcome::LoginRequestRaised("login-req-oauth".to_string())
    );
    assert_eq!(
        runtime_handle.raised_requests(),
        vec![RaisedLoginRequest {
            service: ChatService::Gemini,
            profile_path,
            trigger: LoginAcquisitionTrigger::ManualReauth,
            surface: LoginSurface::LocalDesktop,
        }]
    );
}

/// The reported progress on the fallback path ends with the
/// `RaisingLoginRequest` step succeeding (no interactive-surface steps).
#[test]
fn orchestrator_reports_raise_login_request_progress_on_fallback() {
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
    )
    .with_request_id("login-req-progress");
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = RecordingReporter::default();

    let outcome = block_on(orchestrator.ensure_authenticated(
        ChatService::ChatGpt,
        Path::new("/tmp/default"),
        LoginAcquisitionTrigger::InitialAuthentication,
        &mut reporter,
    ))
    .expect("acquisition raises a login request");

    assert!(matches!(outcome, EnsureAuthOutcome::LoginRequestRaised(_)));
    let steps: Vec<(AcquisitionStep, ProgressState)> =
        reporter.events.iter().map(|event| (event.step, event.state)).collect();
    assert_eq!(
        steps,
        vec![
            (AcquisitionStep::StatusCheck, ProgressState::Started),
            (AcquisitionStep::StatusCheck, ProgressState::Skipped),
            (AcquisitionStep::BrowserSurvey, ProgressState::Started),
            (AcquisitionStep::BrowserSurvey, ProgressState::Succeeded),
            (AcquisitionStep::SessionImport, ProgressState::Started),
            (AcquisitionStep::SessionImport, ProgressState::Skipped),
            (AcquisitionStep::FinalStatusCheck, ProgressState::Started),
            (AcquisitionStep::FinalStatusCheck, ProgressState::Skipped),
            (AcquisitionStep::RaisingLoginRequest, ProgressState::Started),
            (
                AcquisitionStep::RaisingLoginRequest,
                ProgressState::Succeeded
            ),
        ]
    );
    // The interactive-surface progress steps are gone entirely in M1.
    assert!(
        !reporter.events.iter().any(|e| e.step == AcquisitionStep::LoginSurface
            || e.step == AcquisitionStep::BrowserSelection),
        "M1 fallback must not report interactive-surface steps"
    );
}

/// M1 Verification: `e2e_ah_ask_blocks_on_login_request_and_retries`
///
/// The task-less caller drives the orchestrator: on fast-path failure it
/// receives `LoginRequestRaised(id)`, blocks on that id via
/// `poll_login_request_until_done`, and — once the request Completes — retries
/// the provider query. This models the `ah ask` long-poll seam without a task
/// or session, using only the orchestrator + runtime surface.
#[test]
fn e2e_ah_ask_blocks_on_login_request_and_retries() {
    // First `ensure_authenticated` fails the fast path and raises a request.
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
            // Retry after the request completes: the second `ensure_authenticated`
            // status check finds an authenticated session (login landed).
            LoginCheck {
                authenticated: true,
                username: Some("resumed-user".to_string()),
                status: "authenticated".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("cookie import unavailable".to_string()),
        },
    )
    .with_request_id("login-req-e2e")
    .with_poll_result(Ok(()));
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);

    let final_outcome = block_on(async {
        // 1. Attempt — hits the auth error and raises a request.
        let raised = orchestrator
            .ensure_authenticated(
                ChatService::Claude,
                Path::new("/tmp/default"),
                LoginAcquisitionTrigger::InitialAuthentication,
                &mut NoopProgressReporter,
            )
            .await
            .expect("first attempt raises a request");
        let request_id = match raised {
            EnsureAuthOutcome::LoginRequestRaised(id) => id,
            other => panic!("expected LoginRequestRaised, got {other:?}"),
        };

        // 2. Block on the request until it completes (durable wait).
        orchestrator
            .poll_login_request_until_done(&request_id, std::time::Duration::from_secs(5))
            .await
            .expect("request completes");

        // 3. Retry the provider query once the request completes.
        orchestrator
            .ensure_authenticated(
                ChatService::Claude,
                Path::new("/tmp/default"),
                LoginAcquisitionTrigger::InitialAuthentication,
                &mut NoopProgressReporter,
            )
            .await
            .expect("retry succeeds")
    });

    match final_outcome {
        EnsureAuthOutcome::Authenticated(acq) => {
            assert_eq!(acq.username.as_deref(), Some("resumed-user"));
        }
        other => panic!("expected Authenticated on retry, got {other:?}"),
    }

    // The caller blocked on exactly the raised id, then retried.
    assert_eq!(
        runtime_handle.polled_ids(),
        vec!["login-req-e2e".to_string()]
    );
    assert_eq!(
        runtime_handle.calls(),
        vec![
            "verify:claude",
            "survey",
            "import:claude",
            "verify:claude",
            "surface",
            "raise:claude",
            "poll:login-req-e2e",
            "verify:claude",
        ]
    );
}

/// A blocking caller that polls a request which does NOT complete
/// (Expired/Withdrawn) gets an error and must NOT retry the provider.
#[test]
fn blocking_caller_errors_when_login_request_is_withdrawn() {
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
            skipped_reason: Some("cookie import unavailable".to_string()),
        },
    )
    .with_request_id("login-req-withdrawn")
    .with_poll_result(Err(
        "login request login-req-withdrawn was withdrawn".to_string()
    ));
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);

    let error = block_on(async {
        let raised = orchestrator
            .ensure_authenticated(
                ChatService::Claude,
                Path::new("/tmp/default"),
                LoginAcquisitionTrigger::InitialAuthentication,
                &mut NoopProgressReporter,
            )
            .await
            .expect("first attempt raises a request");
        let request_id = match raised {
            EnsureAuthOutcome::LoginRequestRaised(id) => id,
            other => panic!("expected LoginRequestRaised, got {other:?}"),
        };
        orchestrator
            .poll_login_request_until_done(&request_id, std::time::Duration::from_secs(5))
            .await
    })
    .expect_err("withdrawn request errors");
    assert!(error.to_string().contains("withdrawn"));
}

/// e2e_login_completion_unblocks_long_poll
///
/// Interactive-Login-Requests M4 verification (task-less `ah ask` path): a
/// caller with no task/session raises a LoginRequest on the fast-path failure and
/// long-polls it. When completion is auto-detected the poll UNBLOCKS (returns
/// `Ok`), and only then does the caller retry the provider query — which now
/// succeeds against the freshly authenticated session. This is the long-poll
/// counterpart of the task-backed `Session::deliver` resume seam.
#[test]
fn e2e_login_completion_unblocks_long_poll() {
    let runtime = MockRuntime::new(
        vec![
            // Fast path fails: not authenticated yet, raise a request.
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
            // Retry AFTER the long-poll unblocks: the session is now authenticated.
            LoginCheck {
                authenticated: true,
                username: Some("long-poll-user".to_string()),
                status: "authenticated".to_string(),
            },
        ],
        LoginSurface::RemoteView,
        ImportAttempt {
            imported: false,
            skipped_reason: Some("cookie import unavailable".to_string()),
        },
    )
    .with_request_id("login-req-longpoll")
    // Completion: the long-poll resolves Ok (the request transitioned to Completed).
    .with_poll_result(Ok(()));
    let runtime_handle = runtime.clone();
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);

    let outcome = block_on(async {
        let raised = orchestrator
            .ensure_authenticated(
                ChatService::ChatGpt,
                Path::new("/tmp/default"),
                LoginAcquisitionTrigger::InitialAuthentication,
                &mut NoopProgressReporter,
            )
            .await
            .expect("fast-path failure raises a request");
        let request_id = match raised {
            EnsureAuthOutcome::LoginRequestRaised(id) => id,
            other => panic!("expected LoginRequestRaised, got {other:?}"),
        };

        // The task-less caller blocks on the request until completion unblocks it.
        orchestrator
            .poll_login_request_until_done(&request_id, std::time::Duration::from_secs(5))
            .await
            .expect("completion unblocks the long poll");

        // Only after the unblock does the caller retry the provider query.
        orchestrator
            .ensure_authenticated(
                ChatService::ChatGpt,
                Path::new("/tmp/default"),
                LoginAcquisitionTrigger::InitialAuthentication,
                &mut NoopProgressReporter,
            )
            .await
            .expect("retry after unblock succeeds")
    });

    match outcome {
        EnsureAuthOutcome::Authenticated(acq) => {
            assert_eq!(acq.username.as_deref(), Some("long-poll-user"));
        }
        other => panic!("expected Authenticated after unblock, got {other:?}"),
    }

    // The caller polled exactly the raised id, and the retry verify happened
    // strictly AFTER the poll unblocked.
    assert_eq!(
        runtime_handle.polled_ids(),
        vec!["login-req-longpoll".to_string()]
    );
    let calls = runtime_handle.calls();
    let poll_idx = calls
        .iter()
        .position(|c| c == "poll:login-req-longpoll")
        .expect("the caller long-polled the request");
    let retry_idx = calls
        .iter()
        .rposition(|c| c == "verify:chatgpt")
        .expect("the caller retried the provider query");
    assert!(
        poll_idx < retry_idx,
        "the provider retry must happen only after the long poll unblocks"
    );
}

#[test]
fn default_runtime_import_session_reports_empty_survey_reason() {
    let runtime = DefaultLoginAcquisitionRuntime::new();

    let result = block_on(runtime.import_session(
        ChatService::ChatGpt,
        Path::new("/tmp/default"),
        &BrowserSurvey {
            browsers: Vec::new(),
        },
    ))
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

    let result = block_on(runtime.import_session(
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
    ))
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
