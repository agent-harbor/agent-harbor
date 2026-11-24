// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M6: the onboarding REST surface the Electron wizard drives.
//!
//! These drive the REAL endpoints on a REAL server, against a FAKE
//! [`OnboardingBackend`]. The fake is what makes `denied` and `offline`
//! reachable — a real machine cannot be steered into them on demand — and
//! those are exactly the states the wizard has to render. Going over HTTP
//! rather than calling the backend directly is deliberate: the first version
//! of these tests called the fake's own methods and would have passed with the
//! handlers deleted.

use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_core::onboard::connection::{
    EnrollmentState, EnrollmentSummary, OnboardingBackend, PlatformConnectionStatus, SignInPrompt,
};
use ah_core::resident::{ModeStatus, ModeUnavailable, ResidentMode, ResidentModes};
use anyhow::Result;

#[path = "common/mod.rs"]
mod common;
use common::isolated_home::IsolatedHome;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;

/// Start a server whose onboarding endpoints answer from `backend`.
async fn serve(backend: Arc<dyn OnboardingBackend>) -> RestHarness {
    RestHarness::start_with_onboarding(Arc::new(TestTaskController::new()), backend).await
}

async fn post_mode(harness: &RestHarness, mode: &str, enabled: bool) -> Result<serde_json::Value> {
    let body = reqwest::Client::new()
        .post(format!("{}/api/onboard/modes", harness.rest_url))
        .json(&serde_json::json!({ "mode": mode, "enabled": enabled }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(body)
}

async fn get_sign_in_status(harness: &RestHarness) -> Result<serde_json::Value> {
    Ok(reqwest::Client::new()
        .get(format!("{}/api/onboard/sign-in/status", harness.rest_url))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

/// A backend whose answers the test dictates.
#[derive(Default)]
struct FakeBackend {
    connection: Option<PlatformConnectionStatus>,
    modes: std::sync::Mutex<Option<ResidentModes>>,
    /// Modes this machine refuses to switch, with the reason it reports.
    refuses: Vec<(ResidentMode, ModeUnavailable)>,
    set_calls: AtomicUsize,
}

impl FakeBackend {
    fn with_modes(modes: ResidentModes) -> Self {
        Self {
            modes: std::sync::Mutex::new(Some(modes)),
            ..Default::default()
        }
    }

    fn refusing(mut self, mode: ResidentMode, reason: ModeUnavailable) -> Self {
        self.refuses.push((mode, reason));
        self
    }
}

#[async_trait::async_trait]
impl OnboardingBackend for FakeBackend {
    async fn start_sign_in(&self, _server: Option<&str>) -> Result<SignInPrompt> {
        // A fake grant that is immediately displayable, which is all the
        // endpoint's contract promises: something to show, not an approval.
        Ok(SignInPrompt {
            verification_uri: Some("https://example.test/device".into()),
            verification_uri_complete: None,
            user_code: Some("FAKE-CODE".into()),
        })
    }

    async fn detect_platform_connection(&self) -> Result<PlatformConnectionStatus> {
        Ok(self
            .connection
            .clone()
            .unwrap_or_else(|| PlatformConnectionStatus::signed_out("agent-harbor.com", "fake")))
    }

    async fn detect_modes(&self) -> Result<ResidentModes> {
        Ok(self.modes.lock().unwrap().clone().unwrap_or_else(all_available))
    }

    async fn set_mode(&self, mode: ResidentMode, enabled: bool) -> Result<ResidentModes> {
        self.set_calls.fetch_add(1, Ordering::SeqCst);

        // A platform that cannot switch a mode returns an ERROR, the way the
        // real backend does when the autostart engine or the fleet reconcile
        // fails. Modelling refusal as a successful call that happens to report
        // the mode disabled would leave the handler's fallback untested — the
        // first version of this fake did exactly that, and a mutation turning
        // that fallback into a 500 passed unnoticed.
        if let Some((_, reason)) = self.refuses.iter().find(|(m, _)| *m == mode) {
            let mut modes = self.modes.lock().unwrap().clone().unwrap_or_else(all_available);
            modes.set(mode, ModeStatus::unavailable(reason.clone()));
            *self.modes.lock().unwrap() = Some(modes);
            anyhow::bail!("this machine cannot switch {}", mode.as_str());
        }

        let mut modes = self.modes.lock().unwrap().clone().unwrap_or_else(all_available);
        modes.set(mode, ModeStatus::enabled(enabled));
        *self.modes.lock().unwrap() = Some(modes.clone());
        Ok(modes)
    }
}

fn all_available() -> ResidentModes {
    ResidentModes {
        autostart: ModeStatus::enabled(false),
        accept_remote_tasks: ModeStatus::enabled(false),
        quick_launch_shortcuts: ModeStatus::unavailable(ModeUnavailable::Unmanaged),
        always_on_voice: ModeStatus::unavailable(ModeUnavailable::Unmanaged),
    }
}

/// `POST /api/onboard/modes` answers with every mode, is idempotent, and
/// reports a mode it could not apply as still disabled with a reason.
#[tokio::test]
async fn test_onboard_modes_endpoint_returns_resolved_state() -> Result<()> {
    let backend = Arc::new(FakeBackend::with_modes(all_available()).refusing(
        ResidentMode::AcceptRemoteTasks,
        ModeUnavailable::NotSignedIn,
    ));
    let harness = serve(backend.clone()).await;

    // Switching autostart on answers with EVERY mode, not just the one asked
    // about: a partially-applied change has to be visible rather than assumed.
    let body = post_mode(&harness, "autostart", true).await?;
    assert_eq!(body["autostart"]["enabled"], serde_json::json!(true));
    for other in ["acceptRemoteTasks", "quickLaunchShortcuts", "alwaysOnVoice"] {
        assert!(
            body.get(other).is_some(),
            "the answer must describe {other} too; got {body}"
        );
    }

    // Repeating it changes nothing: the wizard may retry without consequence.
    let again = post_mode(&harness, "autostart", true).await?;
    assert_eq!(
        again["autostart"], body["autostart"],
        "setting a mode twice is idempotent"
    );

    // A mode the machine refuses comes back DISABLED with its reason, not as
    // the `true` that was requested, and NOT as an HTTP error. This is what
    // stops a GUI showing a toggle as on when nothing happened.
    let refused = post_mode(&harness, "accept-remote-tasks", true).await?;
    assert_eq!(
        refused["acceptRemoteTasks"]["enabled"],
        serde_json::json!(false),
        "a refused mode must not read as enabled; got {refused}"
    );
    assert_eq!(
        refused["acceptRemoteTasks"]["available"],
        serde_json::json!(false)
    );
    assert!(
        refused["acceptRemoteTasks"]["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "and must carry a reason the user can act on; got {refused}"
    );

    // An unknown mode is refused rather than silently ignored.
    let status = reqwest::Client::new()
        .post(format!("{}/api/onboard/modes", harness.rest_url))
        .json(&serde_json::json!({ "mode": "teleportation", "enabled": true }))
        .send()
        .await?
        .status();
    assert!(
        status.is_client_error(),
        "an unknown mode must be refused; got {status}"
    );

    harness.shutdown();
    Ok(())
}

/// `GET /api/onboard/sign-in/status` reflects what the daemon's reconciliation
/// produced, including the reasons — and leaks no enrollment internals.
#[tokio::test]
async fn test_onboard_signin_status_reports_daemon_enrollment_state() -> Result<()> {
    // Denied: an answer, not a failure.
    let mut denied = PlatformConnectionStatus::signed_out("agent-harbor.com", "fake");
    denied.signed_in = true;
    denied.enrollment = EnrollmentSummary::denied("executor.self_enroll withheld");
    let harness = serve(Arc::new(FakeBackend {
        connection: Some(denied),
        ..Default::default()
    }))
    .await;

    let body = get_sign_in_status(&harness).await?;
    assert_eq!(body["enrollmentState"], serde_json::json!("denied"));
    let summary = body["summary"].as_str().unwrap_or_default();
    assert!(summary.contains("cannot join the fleet"), "got {body}");

    // The anti-requirement, enforced over the wire: nothing about executors,
    // bootstrap tokens or transports may reach the wizard.
    let wire = body.to_string();
    for leak in ["executorId", "bootstrap", "quic", "token"] {
        assert!(
            !wire.to_lowercase().contains(&leak.to_lowercase()),
            "no enrollment implementation detail may cross the wire, found {leak:?} in {wire}"
        );
    }
    harness.shutdown();

    // Offline: the machine joins when it can reach the server; not an error.
    let mut offline = PlatformConnectionStatus::signed_out("agent-harbor.com", "fake");
    offline.signed_in = true;
    offline.enrollment = EnrollmentSummary {
        state: EnrollmentState::Offline,
        executor_id: None,
        fleet_size: None,
        error: Some("connection refused".into()),
    };
    let harness = serve(Arc::new(FakeBackend {
        connection: Some(offline),
        ..Default::default()
    }))
    .await;
    let body = get_sign_in_status(&harness).await?;
    assert_eq!(body["enrollmentState"], serde_json::json!("offline"));
    assert!(body["summary"].as_str().unwrap_or_default().contains("as soon as it can reach"));
    harness.shutdown();

    // Connecting: live, so the wizard is free to move on rather than block.
    let mut connecting = PlatformConnectionStatus::signed_out("agent-harbor.com", "fake");
    connecting.signed_in = true;
    connecting.enrollment = EnrollmentSummary {
        state: EnrollmentState::Connecting,
        executor_id: Some("exec-1".into()),
        fleet_size: Some(2),
        error: None,
    };
    let harness = serve(Arc::new(FakeBackend {
        connection: Some(connecting),
        ..Default::default()
    }))
    .await;
    let body = get_sign_in_status(&harness).await?;
    assert_eq!(body["enrollmentState"], serde_json::json!("connecting"));
    assert_eq!(
        body["summary"].as_str().unwrap(),
        "This machine is in your fleet, alongside 1 others."
    );
    harness.shutdown();
    Ok(())
}

/// The endpoints are live when a backend is injected, and refuse plainly when
/// one is not.
///
/// This is the wiring the REST surface shipped without: the handlers existed,
/// nothing supplied a backend, and every call answered `not implemented`. The
/// production injection lives in the daemon's server bootstrap; this asserts
/// the two halves of that contract from the server's side, with the REAL CLI
/// backend rather than the fake, so a regression in either is visible here.
///
/// The real backend acts on this machine: switching autostart writes the user
/// configuration and the per-user login registration. It runs inside an
/// [`IsolatedHome`] — `AH_HOME`, `HOME`, `XDG_CONFIG_HOME` and `_AH_TEST_HOME`
/// all in a per-test directory, the supervisor commands stood in for — because
/// without it this test once left an enabled `agent-harbor-daemon.service`,
/// `ExecStart` naming this test executable, in the developer's own
/// `~/.config/systemd/user`. The engine now refuses that from any test
/// (`ah_core::resident::RealHostGuard`); the isolation is what lets this one
/// still reach a real answer.
#[tokio::test]
#[serial_test::serial(ah_home)]
async fn the_onboarding_endpoints_are_live_only_when_a_backend_is_injected() -> Result<()> {
    let isolated = IsolatedHome::enter()?;
    let log_path =
        test_log_path("the_onboarding_endpoints_are_live_only_when_a_backend_is_injected")?;
    let mut log = std::fs::File::create(&log_path)?;
    let hint = || {
        let size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log_path.display())
    };
    writeln!(log, "isolated root {}", isolated.root().display())?;

    // Without one: a plain refusal, not a panic and not a misleading answer.
    let bare = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let response = reqwest::Client::new()
        .get(format!("{}/api/onboard/sign-in/status", bare.rest_url))
        .send()
        .await?;
    assert!(
        response.status().is_server_error() || response.status().is_client_error(),
        "a server with no onboarding backend must refuse rather than answer; got {}",
        response.status()
    );
    bare.shutdown();

    // With the real CLI backend: a real answer about this machine. What it
    // says depends on the machine, so the assertion is on the SHAPE — that the
    // endpoint is answering at all, from the production implementation.
    let harness = serve(Arc::new(
        ah_cli::onboard::backend::CliOnboardingBackend::reloading(),
    ))
    .await;
    let body = get_sign_in_status(&harness).await?;
    assert!(
        body.get("signedIn").is_some_and(|v| v.is_boolean()),
        "the real backend must answer with a connection status; got {body}"
    );
    assert!(
        body.get("server").is_some_and(|v| v.is_string()),
        "including the server it would sign in to; got {body}"
    );

    // And the modes endpoint answers from the same backend, describing every
    // mode rather than only the ones this machine happens to support.
    let response = reqwest::Client::new()
        .post(format!("{}/api/onboard/modes", harness.rest_url))
        .json(&serde_json::json!({ "mode": "autostart", "enabled": false }))
        .send()
        .await?;
    assert!(response.status().is_success(), "got {}", response.status());
    let modes: serde_json::Value = response.json().await?;
    writeln!(log, "modes answer {modes}")?;
    for mode in [
        "autostart",
        "acceptRemoteTasks",
        "quickLaunchShortcuts",
        "alwaysOnVoice",
    ] {
        assert!(
            modes.get(mode).is_some(),
            "every mode must be described; got {modes}; {}",
            hint()
        );
    }
    harness.shutdown();

    // Whatever the switch did, it did inside the isolated home: the setting
    // (when written) is in the isolated user configuration, and the only
    // registration paths it could touch are below the isolated home.
    let config =
        std::fs::read_to_string(isolated.ah_home().join("config.toml")).unwrap_or_default();
    writeln!(log, "isolated config.toml:\n{config}")?;
    writeln!(log, "supervisor calls:\n{}", isolated.supervisor_calls())?;
    let registration = isolated
        .home()
        .join(".config/systemd/user")
        .join(ah_core::resident::DAEMON_APP.systemd_unit_name);
    writeln!(
        log,
        "isolated registration {} exists: {}",
        registration.display(),
        registration.exists()
    )?;
    if cfg!(target_os = "linux") {
        assert!(
            registration.exists(),
            "with the home redirected, the real backend registers the startup service in the \
             isolated home; {}",
            hint()
        );
        assert!(
            config.contains("autostart = false"),
            "and records the setting in the isolated user configuration; {}",
            hint()
        );
    }
    Ok(())
}

/// A unique log file for one test, under the workspace's test-log directory.
fn test_log_path(name: &str) -> std::io::Result<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-rest-server/onboard-modes-m6");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(format!("{name}-{}.log", std::process::id())))
}

/// `POST /api/onboard/sign-in` starts a device-flow grant and answers with
/// something the wizard can show: the verification URI and the user code.
/// The body is optional — the wizard may start sign-in against the default
/// server with an empty POST.
#[tokio::test]
async fn test_onboard_sign_in_starts_device_flow_grant() -> Result<()> {
    let harness = serve(Arc::new(FakeBackend::default())).await;

    for labelled in [
        ("empty POST", None),
        (
            "explicit server",
            Some(serde_json::json!({ "server": "https://example.test" })),
        ),
    ] {
        let (label, payload) = labelled;
        let request =
            reqwest::Client::new().post(format!("{}/api/onboard/sign-in", harness.rest_url));
        let request = match payload {
            Some(json) => request.json(&json),
            None => request,
        };
        let body: serde_json::Value = request.send().await?.error_for_status()?.json().await?;
        assert_eq!(
            body["verificationUri"].as_str(),
            Some("https://example.test/device"),
            "{label} must answer with somewhere for the human to go; got {body}"
        );
        assert_eq!(
            body["userCode"].as_str(),
            Some("FAKE-CODE"),
            "{label} must answer with the code the human types; got {body}"
        );
    }

    harness.shutdown();
    Ok(())
}
