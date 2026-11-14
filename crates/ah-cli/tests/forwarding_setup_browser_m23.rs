// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

//! Credential-Automation M23 (CM5 parts A2, B and C): the production
//! visible-window browser backend, end to end
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Visible-window browser
//! backend", "Testing the browser backend", for part B the Outlook and Yahoo
//! playbooks and "Visible-window hardening", and for part C the Fastmail and
//! Proton Mail playbooks).
//!
//! The real `ElectronSetupBrowser` — the Electron automation host launching
//! a headed real Chromium over Playwright's debugging pipe, with a
//! throw-away profile — runs the real `GmailUiPlaybook` through the real
//! `PlaybookRunner` against the Gmail-like hermetic mock of
//! `ah-cred-test-server`, which renders Gmail's labels and no mock-only
//! attributes. The forwarding confirmation the mock sends goes through the
//! signed inbound message API of an in-process `ah-rest-server` (SQLite) —
//! DKIM verification and purpose dispatch — and is taken by the
//! `ForwardingSetupSession` through `RestLoginMailChannel`. The browser is
//! headed on the test runner's display (Xvfb under the `just test-*`
//! recipes that provide one, otherwise Agent Harbor's nested compositor):
//! the same launch path as production, never `--headless`.
//!
//! # Fakes, and why each is justified
//!
//! * **The mail provider** is the mock Gmail: a real Gmail account cannot be
//!   used in CI, and the operator's accounts are out of bounds.
//! * **The human at the window** is simulated at the mock: where a person
//!   would sign in, or complete "Verify it's you", in the window, the test
//!   completes the mock's sign-in or challenge over HTTP while the runner
//!   polls, and the page in the real window (which reloads itself) moves on.
//!   Driving the window's input for a person would need a desktop
//!   input-injection stack and would test that stack, not this backend.
//! * **The operator closing the window** is a SIGTERM to the window's
//!   browser process, which is what closing Chrome's last window does to it.
//! * **DNS** (`FixtureDns` in the support modules): real DNS would tie the
//!   test to the network and to zones nobody can publish test keys in. The
//!   DKIM signatures are real.
//! * **The internet between Gmail and Agent Harbor** is the relay task, as in
//!   `ah-rest-server/tests/email_forwarding_playbooks.rs`.
//! * **Part B**: the Outlook-on-the-web-like and Yahoo-like mocks stand in for
//!   Microsoft and Yahoo for the same reasons as the Gmail mock. The window
//!   is placed off-screen through the host's loopback-only `placeWindow` test
//!   seam (a person would drag it there or unplug a monitor), and a browser
//!   made headless by its wrapper is a `google-chrome` script first on `PATH`
//!   that appends `--headless=new`, as a distribution wrapper's flags would.
//! * **Part C**: the Fastmail-like and Proton-like mocks stand in for Fastmail
//!   and Proton for the same reasons; Proton's invitation goes through the
//!   same signed inbound message API as Gmail's confirmation.
//! * **Tier 2 (part T2A)**: the setup agent's model is `ScriptedSetupPolicy`.
//!   The setup agent's model is the only non-deterministic component. These
//!   tests verify guarantees the harness enforces for any model output: the
//!   tool schema and its rejection of other calls, redaction of what leaves
//!   the machine, sensitive-field and destructive-action refusals, operator
//!   approvals, budgets, and a gate that reads the page and tests delivery
//!   itself. Because the guarantees must hold whatever the model does, a
//!   scripted or recorded model, including adversarial scripts, tests them
//!   completely, and deterministically. A live model would make the tests
//!   non-deterministic and costly, would need a provider credential in CI,
//!   and would send mock page content to a third party on every run. The
//!   web-mail is the custom mock (`webmail/custom.rs`), which no Tier-1
//!   playbook knows, because a real corporate web-mail cannot be used in CI;
//!   the operator is `AgentOperator`, which answers the approvals and probe
//!   steps and "requests" the probe and check mails by having the mock
//!   receive them (the only way to produce mail from `mail.anthropic.com`
//!   without the real provider). The shared fixtures are in
//!   `tier2_agent_support`, whose header gives the same reasons.
//! * **Tier 2 (part T2B)**: the model is the LLM API proxy's scenario
//!   playback (`llm-api-proxy test-server` playing
//!   `tests/scenarios/credentials/setup_agent_custom_webmail.yaml`, whose
//!   `llmResponse` and `agentToolUse` events become chat-completions answers
//!   with `tool_calls`), reached by the real `LlmSetupPolicy` over HTTP on
//!   loopback. The setup agent's model is the only non-deterministic
//!   component. These tests verify guarantees the harness enforces for any
//!   model output: the tool schema and its rejection of other calls,
//!   redaction of what leaves the machine, sensitive-field and
//!   destructive-action refusals, operator approvals, budgets, and a gate
//!   that reads the page and tests delivery itself. Because the guarantees
//!   must hold whatever the model does, a scripted or recorded model,
//!   including adversarial scripts, tests them completely, and
//!   deterministically. A live model would make the tests non-deterministic
//!   and costly, would need a provider credential in CI, and would send mock
//!   page content to a third party on every run. How well a particular model
//!   drives an unknown web-mail is measured by the operator-run evaluation
//!   of part T2B step 4, not by these tests. **The operator** is a scripted
//!   terminal behind the CLI's own `TerminalOperator`: it reads the prompts
//!   `setup` prints and answers them, completing the security check in the
//!   mock and having the mock receive the sign-in and check mails it is asked
//!   to request (as `AgentOperator` does for part T2A). The test enters
//!   `setup --mode agent-interactive` below its argument parsing
//!   (`resolve_policy`, `run_agent_session`, `write_agent_result`), because
//!   the command proper refuses a loopback web-mail and needs a real
//!   terminal; the refusals of the command proper are covered by
//!   `credentials_email_forwarding`.
//!
//! When the browser stack (the built Electron automation host or a
//! Chromium-family browser) is missing, the test reports a skip through the
//! skip tracker; it never passes silently. Every fixture value is invented.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

#[path = "../../ah-rest-server/tests/inbound_email_support/mod.rs"]
mod inbound_email_support;
#[path = "../../ah-rest-server/tests/login_mailboxes_support/mod.rs"]
mod login_mailboxes_support;
#[path = "../../ah-rest-server/tests/tier2_agent_support/mod.rs"]
mod tier2_agent_support;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::credentials::email_forwarding::{LoginMailboxClient, RestLoginMailChannel, ServerAuth};
use ah_cli::credentials::setup_browser::{
    ElectronSetupBrowser, SetupBrowserOptions, SetupDisplay, SetupProfile,
};
use ah_cred_test_server::webmail::{
    OutboundKind, OutboundMail, StepUpTrigger, WebmailConfig, WebmailHandle, serve_webmail,
};
use ah_credentials::forwarding_setup::{
    AppliedChange, GmailUiPlaybook, MailProvider, OperatorPrompter, PlaybookError, PlaybookRunner,
    PlaybookTarget, RunnerConfig, SetupBrowser, SetupRequest, StepKind, StepOutcome, StepRecord,
    StepUpKind, StepUpPrompt, WindowMode,
};
use inbound_email_support::{TestLog, dkim_sign, unsigned_message};
use login_mailboxes_support::*;

const KEY: &str = "fwd-browser-key-6d3e1a";

/// Why the browser stack is missing on this host, if it is.
fn missing_browser_stack() -> Option<String> {
    if let Err(error) = ah_core::nodejs_interpreter::find_electron_for_automation() {
        return Some(format!(
            "the Electron automation host is not built ({error}); run `just electron-build-dev`"
        ));
    }
    let browsers = [
        "google-chrome",
        "google-chrome-stable",
        "chromium-browser",
        "chromium",
        "brave-browser",
    ];
    if !browsers.iter().any(|b| which::which(b).is_ok()) {
        return Some(
            "no Chromium-family browser is on PATH (the dev shell provides chromium)".to_string(),
        );
    }
    None
}

/// What the relay did with each message to the login address.
type Relayed = Arc<Mutex<Vec<(OutboundKind, String)>>>;

/// Deliver everything the mock sends to `address` through `server`'s inbound
/// message API (header: Fakes).
fn relay(
    mock: &WebmailHandle,
    server: Arc<Replica>,
    address: String,
) -> (Relayed, tokio::task::JoinHandle<()>) {
    relay_outbox(mock.take_outbox(), server, address)
}

/// [`relay`] for any mock's outbox.
fn relay_outbox(
    mut outbox: tokio::sync::mpsc::UnboundedReceiver<OutboundMail>,
    server: Arc<Replica>,
    address: String,
) -> (Relayed, tokio::task::JoinHandle<()>) {
    let relayed: Relayed = Arc::default();
    let record = Arc::clone(&relayed);
    let task = tokio::spawn(async move {
        while let Some(mail) = outbox.recv().await {
            if !mail.to.eq_ignore_ascii_case(&address) {
                continue;
            }
            let domain = mail.from.rsplit('@').next().unwrap_or_default().to_string();
            let body = mail.body.replace('\n', "\r\n");
            let signed = dkim_sign(&unsigned_message(&mail.from, &mail.subject, &body), &domain);
            let outcome = server.deliver(&signed, &address).await;
            record.lock().unwrap().push((mail.kind, outcome));
        }
    });
    (relayed, task)
}

/// What the simulated person does at a step-up prompt (header: Fakes).
#[derive(Clone)]
enum AtTheWindow {
    /// Sign in / complete the challenge after a moment.
    Complete,
    /// Close the window when this step is challenged.
    CloseWindowAt(&'static str),
}

/// Completes a step-up of the given kind at the mock, as the person at the
/// window would.
type Complete = Arc<dyn Fn(StepUpKind) + Send + Sync>;

/// The Gmail mock's completion: sign in, or pass "Verify it's you".
fn at_gmail(mock: &Arc<WebmailHandle>) -> Complete {
    let mock = Arc::clone(mock);
    Arc::new(move |kind| match kind {
        StepUpKind::SignIn => mock.complete_sign_in(),
        _ => mock.complete_step_up(),
    })
}

/// The operator (header: Fakes).
struct Operator {
    complete: Complete,
    behaviour: AtTheWindow,
    user_data_dir: PathBuf,
    events: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl OperatorPrompter for Operator {
    async fn step_up_required(&self, prompt: &StepUpPrompt) {
        assert!(prompt.instructions.contains("browser window"));
        self.events.lock().unwrap().push(format!(
            "required:{}:{}",
            prompt.step,
            prompt.kind.as_str()
        ));
        match &self.behaviour {
            AtTheWindow::CloseWindowAt(step) if *step == prompt.step => {
                close_browser_window(&self.user_data_dir);
            }
            _ => {
                let complete = Arc::clone(&self.complete);
                let kind = prompt.kind;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    complete(kind);
                });
            }
        }
    }

    async fn step_up_cleared(&self, prompt: &StepUpPrompt) {
        self.events.lock().unwrap().push(format!("cleared:{}", prompt.step));
    }

    async fn notice(&self, _message: &str) {
        self.events.lock().unwrap().push("notice".to_string());
    }
}

/// SIGTERM the window's browser process: the main process whose command line
/// names `user_data_dir` (renderers and helpers carry `--type=`). Closing
/// Chrome's last window ends that process the same way.
fn close_browser_window(user_data_dir: &Path) {
    let needle = user_data_dir.display().to_string();
    let mut signalled = 0;
    let mut seen = Vec::new();
    for entry in std::fs::read_dir("/proc").expect("read /proc").flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = raw
            .split(|b| *b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        for arg in args.iter().filter(|a| a.contains("user-data-dir")) {
            seen.push(format!("{pid}: {arg}"));
        }
        if args.iter().any(|a| a.contains(&needle))
            && !args.iter().any(|a| a.starts_with("--type="))
        {
            // SAFETY: plain syscall on a pid we just read.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            signalled += 1;
        }
    }
    assert!(
        signalled > 0,
        "the window's browser process for {needle} was not found among {seen:?}"
    );
}

fn config(step_up_timeout: Duration) -> RunnerConfig {
    RunnerConfig {
        poll_interval: Duration::from_millis(250),
        step_up_timeout,
        confirmation_timeout: Duration::from_secs(60),
        max_step_ups_per_step: 3,
        confirmation_ttl: Some(Duration::from_secs(300)),
    }
}

fn transcript(records: &[StepRecord]) -> Vec<String> {
    records
        .iter()
        .map(|r| {
            let outcome = match r.outcome {
                StepOutcome::Done => "done".to_string(),
                StepOutcome::AlreadySatisfied => "already-satisfied".to_string(),
                StepOutcome::StepUpCleared(kind) => format!("step-up-cleared:{}", kind.as_str()),
            };
            format!("{}:{}:{outcome}", r.step, r.kind.as_str())
        })
        .collect()
}

/// Open the real setup window on the mock, signed out (a throw-away profile
/// starts that way).
async fn open_window(mock: &WebmailHandle) -> ElectronSetupBrowser {
    let target = PlaybookTarget::hermetic(&mock.base).expect("loopback");
    ElectronSetupBrowser::open(SetupBrowserOptions {
        provider: MailProvider::ConsumerGmail,
        start_url: GmailUiPlaybook::fwdandpop_url(&target),
        target,
        profile: SetupProfile::Throwaway,
        display: SetupDisplay::Hermetic,
    })
    .await
    .expect("the setup window opens")
}

/// CM5 part A2 verification (see the module documentation).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_real_browser_backend_drives_mock_gmail_end_to_end() -> anyhow::Result<()> {
    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new("forwarding-setup-browser-m23");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "browser-setup-user")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);
    let client = || {
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client")
    };

    // --- Leg 1: the whole playbook in the real window.
    let account = "gmail-in-a-window";
    let address = owner.setup_address(account).await;
    let mock = Arc::new(
        serve_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            WebmailConfig::default(),
        )
        .await
        .expect("mock gmail"),
    );
    mock.sign_out();
    mock.set_step_up(StepUpTrigger::OnAddForwardingAddress);
    let (relayed, _relay) = relay(&mock, Arc::clone(&server), address.clone());
    let browser = open_window(&mock).await;
    let evidence = browser.evidence().clone();
    log.record(format!("visibility evidence: {evidence:?}"));
    assert_eq!(browser.window_mode(), WindowMode::VisibleManaged);
    assert!(evidence.headed, "the window is headed");
    assert!(
        evidence.is_visible(),
        "the window proved it is visible: {evidence:?}"
    );
    let profile_dir = browser.user_data_dir().expect("a throw-away profile");
    assert!(profile_dir.is_dir());
    let throwaway_root = profile_dir.parent().expect("profile root").to_path_buf();

    let operator = Operator {
        complete: at_gmail(&mock),
        behaviour: AtTheWindow::Complete,
        user_data_dir: profile_dir.clone(),
        events: Mutex::default(),
    };
    let channel = RestLoginMailChannel::new(client(), account);
    let request = SetupRequest {
        inbound: address.clone(),
        sender_domains: vec![CLAUDE_SENDER.to_string()],
        target: PlaybookTarget::hermetic(&mock.base).expect("loopback"),
    };
    let playbook = GmailUiPlaybook::new(MailProvider::ConsumerGmail).expect("playbook");
    let outcome = PlaybookRunner::new(&channel, &operator)
        .expect("runner")
        .with_browser(&browser)
        .with_config(config(Duration::from_secs(60)))
        .run(&playbook, &request)
        .await;
    let events = operator.events.lock().unwrap().clone();
    let report = match outcome {
        Ok(report) => report,
        Err(failure) => {
            log.record(format!(
                "leg 1 failed: {}; transcript {:?}; events {events:?}",
                failure.summary(),
                transcript(&failure.transcript)
            ));
            panic!("{}", failure.summary());
        }
    };
    let steps = transcript(&report.transcript);
    log.record(format!(
        "leg 1: {steps:?}; events {events:?}; relayed {:?}",
        relayed.lock().unwrap()
    ));
    assert_eq!(
        steps.first().map(String::as_str),
        Some("observe:step-up:step-up-cleared:sign-in"),
        "the throw-away profile starts with a sign-in step-up"
    );
    assert!(steps.contains(&"register-forwarding-address:step-up:step-up-cleared:password".into()));
    assert!(steps.contains(&"register-forwarding-address:browser:done".into()));
    assert!(steps.contains(&"await-confirmation:await-confirmation:done".into()));
    assert!(steps.contains(&"create-sender-filter:browser:done".into()));
    assert_eq!(
        steps.last().map(String::as_str),
        Some("verify-scope:verify:done")
    );
    assert!(
        events.starts_with(&["required:observe:sign-in".to_string()]),
        "{events:?}"
    );
    assert_eq!(
        report.applied,
        [
            AppliedChange::ForwardingAddressRegistered,
            AppliedChange::ForwardingAddressConfirmed,
            AppliedChange::SenderFilterCreated
        ]
    );
    assert_eq!(report.scope.scoped_filters, 1);
    assert!(!report.scope.global_forwarding_elsewhere);
    assert!(mock.sign_in_pages_served() >= 1);
    assert!(mock.step_up_pages_served() >= 1);
    let settings = mock.settings();
    assert_eq!(
        settings.addresses.len(),
        1,
        "registered once despite the re-run"
    );
    assert!(settings.addresses[0].verified);
    assert_eq!(settings.auto_forward, None);
    assert_eq!(settings.filters.len(), 1);
    assert_eq!(settings.filters[0].from.as_deref(), Some(CLAUDE_SENDER));
    assert_eq!(settings.filters[0].forward, address.to_ascii_lowercase());
    assert_eq!(
        relayed.lock().unwrap().first().cloned(),
        Some((
            OutboundKind::ForwardingConfirmation,
            "delivered".to_string()
        )),
        "the confirmation went through the real inbound message API"
    );
    let closed = browser.close().await;
    assert!(
        closed.cleanup_warning.is_none(),
        "{:?}",
        closed.cleanup_warning
    );
    assert!(
        !throwaway_root.exists(),
        "the throw-away profile is deleted when the window closes"
    );

    // --- Leg 2: the operator closes the window mid-run.
    let account = "gmail-window-closed";
    let address = owner.setup_address(account).await;
    let mock = Arc::new(
        serve_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            WebmailConfig::default(),
        )
        .await
        .expect("mock gmail"),
    );
    mock.set_step_up(StepUpTrigger::OnCreateFilter);
    let (_relayed, _relay) = relay(&mock, Arc::clone(&server), address.clone());
    let browser = open_window(&mock).await;
    let profile_dir = browser.user_data_dir().expect("a throw-away profile");
    let throwaway_root = profile_dir.parent().expect("profile root").to_path_buf();
    let operator = Operator {
        complete: at_gmail(&mock),
        behaviour: AtTheWindow::CloseWindowAt("create-sender-filter"),
        user_data_dir: profile_dir,
        events: Mutex::default(),
    };
    let channel = RestLoginMailChannel::new(client(), account);
    let request = SetupRequest {
        inbound: address.clone(),
        sender_domains: vec![CLAUDE_SENDER.to_string()],
        target: PlaybookTarget::hermetic(&mock.base).expect("loopback"),
    };
    let failure = PlaybookRunner::new(&channel, &operator)
        .expect("runner")
        .with_browser(&browser)
        .with_config(config(Duration::from_secs(60)))
        .run(&playbook, &request)
        .await
        .expect_err("the window was closed");
    log.record(format!(
        "leg 2: {}; transcript {:?}",
        failure.summary(),
        transcript(&failure.transcript)
    ));
    assert_eq!(failure.error, PlaybookError::WindowClosed);
    assert_eq!(failure.error.code(), "window-closed");
    assert_eq!(
        failure.applied,
        [
            AppliedChange::ForwardingAddressRegistered,
            AppliedChange::ForwardingAddressConfirmed
        ],
        "the report keeps the changes made before the window closed"
    );
    assert!(
        failure
            .transcript
            .iter()
            .all(|r| r.step != "create-sender-filter" || r.kind == StepKind::StepUp),
        "the filter step never completed"
    );
    assert!(mock.settings().filters.is_empty());
    assert!(browser.is_closed());
    assert!(!failure.summary().contains(&address));
    let closed = browser.close().await;
    assert!(
        closed.cleanup_warning.is_none(),
        "{:?}",
        closed.cleanup_warning
    );
    assert!(!throwaway_root.exists());
    Ok(())
}

/// Write a minimal Agent Browser Profile `name` under `profiles_dir` (the
/// metadata `ah browser-profiles create` writes), without its managed
/// Chromium directory, which setup creates.
fn create_browser_profile(profiles_dir: &Path, name: &str) -> PathBuf {
    let profile_dir = profiles_dir.join(name);
    std::fs::create_dir_all(&profile_dir).expect("profile dir");
    let now = chrono::Utc::now().to_rfc3339();
    std::fs::write(
        profile_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "schemaVersion": 1,
            "profileName": name,
            "description": null,
            "createdAt": now,
            "updatedAt": now,
            "createdBy": ["ah-cli-test"],
            "loginExpectations": [],
        }))
        .expect("metadata json"),
    )
    .expect("metadata");
    profile_dir
}

/// CM5 part A2 (spec § 4, "Profile"): `--browser-profile <NAME>` runs the
/// whole playbook in the real window on the existing profile's managed
/// Chromium directory, holds the profile's `.ah-browser.lock` for the run (a
/// second setup on it is refused), keeps the profile when the window closes,
/// and releases the lock; a profile that does not exist is refused before
/// any window opens.
///
/// A plain `#[test]` that builds its runtime: the profile root is selected
/// through `AGENT_BROWSER_PROFILES_DIR`, which must be set before any other
/// thread of the test process exists (nextest runs each test in its own
/// process).
#[test]
#[serial_test::serial(env)]
fn test_real_browser_backend_runs_in_a_locked_browser_profile() {
    let _env = env_snapshot::EnvSnapshot::take();
    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip_void!(reason.as_str());
    }
    let profiles = tempfile::tempdir().expect("profiles dir");
    std::env::set_var(
        agent_browser_profiles::ENV_BASE_DIR,
        profiles.path().as_os_str(),
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(browser_profile_run(profiles.path()));
}

async fn browser_profile_run(profiles_dir: &Path) {
    let mut log = TestLog::new("forwarding-setup-browser-profile-m23");
    let mock = Arc::new(
        serve_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            WebmailConfig::default(),
        )
        .await
        .expect("mock gmail"),
    );
    let target = PlaybookTarget::hermetic(&mock.base).expect("loopback");
    let options = |profile: &str| SetupBrowserOptions {
        provider: MailProvider::ConsumerGmail,
        start_url: GmailUiPlaybook::fwdandpop_url(&target),
        target: target.clone(),
        profile: SetupProfile::Managed(profile.to_string()),
        display: SetupDisplay::Hermetic,
    };

    // A profile that does not exist is refused, and nothing is created.
    let missing = ElectronSetupBrowser::open(options("no-such-profile"))
        .await
        .expect_err("a missing profile is refused");
    log.record(format!("missing profile: {missing:#}"));
    assert!(
        format!("{missing:#}").contains("does not exist"),
        "{missing:#}"
    );
    assert!(format!("{missing:#}").contains("ah browser-profiles create no-such-profile"));
    assert!(!profiles_dir.join("no-such-profile").exists());

    // The window opens on the profile's managed Chromium directory and holds
    // its lock.
    let profile_dir = create_browser_profile(profiles_dir, "mail-profile");
    let browser = ElectronSetupBrowser::open(options("mail-profile"))
        .await
        .expect("the setup window opens on the profile");
    let chromium_dir =
        std::fs::canonicalize(profile_dir.join("browsers").join("chromium")).expect("chromium");
    assert_eq!(browser.user_data_dir(), Some(chromium_dir.clone()));
    let lock_path = profile_dir.join(".ah-browser.lock");
    let lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&lock_path).expect("the lock is held"))
            .expect("lock json");
    log.record(format!("lock: {lock}"));
    assert!(
        lock["instance_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("forwarding-setup-")),
        "{lock}"
    );
    assert_eq!(lock["pid"], serde_json::json!(std::process::id()));
    assert_eq!(lock["profile"], "mail-profile");
    // A second setup on the same profile is refused while the first runs.
    let busy = ElectronSetupBrowser::open(options("mail-profile"))
        .await
        .expect_err("the profile is locked");
    log.record(format!("second setup: {busy:#}"));
    assert!(format!("{busy:#}").contains("is in use"), "{busy:#}");

    // The whole playbook runs in the profile's window.
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "browser-profile-user")],
        )))
        .await,
    );
    let account = "gmail-in-a-profile";
    let address = server.api_key(KEY).setup_address(account).await;
    let (relayed, _relay) = relay(&mock, Arc::clone(&server), address.clone());
    let operator = Operator {
        complete: at_gmail(&mock),
        behaviour: AtTheWindow::Complete,
        user_data_dir: chromium_dir.clone(),
        events: Mutex::default(),
    };
    let client =
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client");
    let channel = RestLoginMailChannel::new(client, account);
    let request = SetupRequest {
        inbound: address.clone(),
        sender_domains: vec![CLAUDE_SENDER.to_string()],
        target: target.clone(),
    };
    let playbook = GmailUiPlaybook::new(MailProvider::ConsumerGmail).expect("playbook");
    let report = PlaybookRunner::new(&channel, &operator)
        .expect("runner")
        .with_browser(&browser)
        .with_config(config(Duration::from_secs(60)))
        .run(&playbook, &request)
        .await
        .unwrap_or_else(|failure| {
            panic!(
                "{}; transcript {:?}",
                failure.summary(),
                transcript(&failure.transcript)
            )
        });
    log.record(format!(
        "profile run: {:?}; relayed {:?}",
        transcript(&report.transcript),
        relayed.lock().unwrap()
    ));
    assert_eq!(
        report.applied,
        [
            AppliedChange::ForwardingAddressRegistered,
            AppliedChange::ForwardingAddressConfirmed,
            AppliedChange::SenderFilterCreated
        ]
    );
    assert_eq!(report.scope.scoped_filters, 1);
    assert_eq!(mock.settings().filters.len(), 1);

    // Closing keeps the profile (the browser wrote its state there) and
    // releases the lock.
    let closed = browser.close().await;
    assert!(
        closed.cleanup_warning.is_none(),
        "{:?}",
        closed.cleanup_warning
    );
    assert!(chromium_dir.is_dir(), "the profile is kept");
    assert!(
        std::fs::read_dir(&chromium_dir).expect("chromium dir").next().is_some(),
        "the browser used the profile's directory"
    );
    assert!(profile_dir.join("metadata.json").is_file());
    assert!(!lock_path.exists(), "the lock is released");
}

// ===========================================================================
// CM5 part B
// ===========================================================================

use ah_cred_test_server::webmail::outlook::{
    MockRuleAction, OutlookConfig, OutlookStepUp, serve_outlook,
};
use ah_cred_test_server::webmail::yahoo::{
    YahooAction, YahooConfig, YahooEditor, YahooFilter, serve_yahoo,
};
use ah_credentials::forwarding_setup::{
    Fallback, MicrosoftAccount, OutlookUiPlaybook, Playbook, UnavailableReason, WindowBounds,
    WindowPlacement, YahooUiPlaybook,
};

/// Open the real setup window for `provider` at `start_url` on the mock at
/// `base` (a throw-away profile).
async fn open_window_at(
    provider: MailProvider,
    base: &str,
    start_url: impl Fn(&PlaybookTarget) -> String,
) -> ElectronSetupBrowser {
    let target = PlaybookTarget::hermetic(base).expect("loopback");
    ElectronSetupBrowser::open(SetupBrowserOptions {
        provider,
        start_url: start_url(&target),
        target,
        profile: SetupProfile::Throwaway,
        display: SetupDisplay::Hermetic,
    })
    .await
    .expect("the setup window opens")
}

async fn run_in_window(
    playbook: &dyn Playbook,
    browser: &ElectronSetupBrowser,
    channel: &RestLoginMailChannel,
    complete: Complete,
    address: &str,
    base: &str,
) -> (
    Result<
        ah_credentials::forwarding_setup::SetupReport,
        Box<ah_credentials::forwarding_setup::SetupFailure>,
    >,
    Vec<String>,
) {
    let operator = Operator {
        complete,
        behaviour: AtTheWindow::Complete,
        user_data_dir: browser.user_data_dir().expect("profile"),
        events: Mutex::default(),
    };
    let request = SetupRequest {
        inbound: address.to_string(),
        sender_domains: vec![CLAUDE_SENDER.to_string()],
        target: PlaybookTarget::hermetic(base).expect("loopback"),
    };
    let outcome = PlaybookRunner::new(channel, &operator)
        .expect("runner")
        .with_browser(browser)
        .with_config(config(Duration::from_secs(60)))
        .run(playbook, &request)
        .await;
    let events = operator.events.lock().unwrap().clone();
    (outcome, events)
}

/// CM5 part B verification: the Outlook browser playbook in the real window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_real_browser_backend_drives_mock_owa_end_to_end() -> anyhow::Result<()> {
    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new("forwarding-setup-browser-owa-m23");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "owa-setup-user")],
        )))
        .await,
    );
    let account = "outlook-in-a-window";
    let address = server.api_key(KEY).setup_address(account).await;
    let mock = Arc::new(
        serve_outlook(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            OutlookConfig::default(),
        )
        .await
        .expect("mock outlook"),
    );
    mock.sign_out();
    mock.set_step_up(OutlookStepUp::OnForwardingPage);
    let browser = open_window_at(MailProvider::OutlookM365, &mock.base, |target| {
        OutlookUiPlaybook::rules_url(target, MicrosoftAccount::Personal)
    })
    .await;
    assert!(browser.evidence().is_visible(), "{:?}", browser.evidence());
    let complete: Complete = {
        let mock = Arc::clone(&mock);
        Arc::new(move |kind| match kind {
            StepUpKind::SignIn => mock.complete_sign_in(),
            _ => mock.complete_step_up(),
        })
    };
    let client =
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client");
    let channel = RestLoginMailChannel::new(client, account);
    let playbook = OutlookUiPlaybook::new(MicrosoftAccount::Personal);
    let (outcome, events) = run_in_window(
        &playbook, &browser, &channel, complete, &address, &mock.base,
    )
    .await;
    let report = outcome.unwrap_or_else(|failure| {
        panic!(
            "{}; transcript {:?}; events {events:?}",
            failure.summary(),
            transcript(&failure.transcript)
        )
    });
    let steps = transcript(&report.transcript);
    log.record(format!("owa: {steps:?}; events {events:?}"));
    assert_eq!(
        steps,
        [
            "observe:step-up:step-up-cleared:sign-in",
            "observe:step-up:step-up-cleared:unknown",
            "create-redirect-rule:browser:done",
            "verify-scope:verify:done",
        ]
    );
    assert_eq!(report.applied, [AppliedChange::RedirectRuleCreated]);
    assert!(report.scope.global_forwarding_checked);
    let rules = mock.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].name, "Agent Harbor login mail");
    assert_eq!(rules[0].sender_contains, ["@mail.anthropic.com"]);
    assert_eq!(rules[0].action, Some(MockRuleAction::Redirect));
    assert_eq!(rules[0].to, [address.to_ascii_lowercase()]);
    assert!(rules[0].enabled && !rules[0].stop_processing);
    let closed = browser.close().await;
    assert!(
        closed.cleanup_warning.is_none(),
        "{:?}",
        closed.cleanup_warning
    );
    Ok(())
}

/// CM5 part B verification: the Yahoo playbook in the real window, against
/// both editor variants.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_real_browser_backend_drives_mock_yahoo_end_to_end() -> anyhow::Result<()> {
    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new("forwarding-setup-browser-yahoo-m23");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "yahoo-setup-user")],
        )))
        .await,
    );
    let client = || {
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client")
    };
    let completer = |mock: &Arc<ah_cred_test_server::webmail::yahoo::YahooHandle>| -> Complete {
        let mock = Arc::clone(mock);
        Arc::new(move |kind| match kind {
            StepUpKind::SignIn => mock.complete_sign_in(),
            _ => mock.complete_step_up(),
        })
    };

    // --- Leg 1: folder moves only: the refusal, nothing changed.
    let account = "yahoo-folders-only";
    let address = server.api_key(KEY).setup_address(account).await;
    let mock = Arc::new(
        serve_yahoo(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            YahooConfig::default(),
        )
        .await
        .expect("mock yahoo"),
    );
    let mine = YahooFilter {
        name: "Receipts".into(),
        from: Some(("contains".into(), "@shop.example".into())),
        subject: None,
        action: YahooAction::Folder("Archive".into()),
    };
    mock.seed_filter(mine.clone());
    let browser = open_window_at(
        MailProvider::YahooMail,
        &mock.base,
        YahooUiPlaybook::start_url,
    )
    .await;
    let channel = RestLoginMailChannel::new(client(), account);
    let (outcome, events) = run_in_window(
        &YahooUiPlaybook::new(),
        &browser,
        &channel,
        completer(&mock),
        &address,
        &mock.base,
    )
    .await;
    let failure = outcome.expect_err("folder moves only");
    log.record(format!(
        "yahoo leg 1: {}; {:?}; events {events:?}",
        failure.summary(),
        transcript(&failure.transcript)
    ));
    assert_eq!(
        failure.error,
        PlaybookError::SenderScopedForwardingUnavailable {
            reason: UnavailableReason::NoPerSenderForward
        }
    );
    assert!(failure.applied.is_empty());
    assert_eq!(failure.fallbacks, Fallback::ALL);
    assert_eq!(mock.filters(), [mine]);
    assert_eq!(mock.editor_opened(), 1);
    assert_eq!(mock.mailbox_writes(), 0);
    let _ = browser.close().await;

    // --- Leg 2: forward-verifies-itself (hermetic target): the scoped
    // filter, the verification through the real inbound message API.
    let account = "yahoo-forward";
    let address = server.api_key(KEY).setup_address(account).await;
    let mock = Arc::new(
        serve_yahoo(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            YahooConfig {
                editor: YahooEditor::ForwardVerifiesItself,
                mail_plus: true,
                ..YahooConfig::default()
            },
        )
        .await
        .expect("mock yahoo"),
    );
    mock.sign_out();
    let (relayed, _relay) = relay_outbox(mock.take_outbox(), Arc::clone(&server), address.clone());
    let browser = open_window_at(
        MailProvider::YahooMail,
        &mock.base,
        YahooUiPlaybook::start_url,
    )
    .await;
    let channel = RestLoginMailChannel::new(client(), account);
    let (outcome, events) = run_in_window(
        &YahooUiPlaybook::new(),
        &browser,
        &channel,
        completer(&mock),
        &address,
        &mock.base,
    )
    .await;
    let report = outcome.unwrap_or_else(|failure| {
        panic!(
            "{}; transcript {:?}; events {events:?}",
            failure.summary(),
            transcript(&failure.transcript)
        )
    });
    let steps = transcript(&report.transcript);
    log.record(format!(
        "yahoo leg 2: {steps:?}; relayed {:?}",
        relayed.lock().unwrap()
    ));
    assert_eq!(
        steps,
        [
            "observe:step-up:step-up-cleared:sign-in",
            "probe-filter-editor:browser:done",
            "create-forward-filter:browser:done",
            "await-confirmation:await-confirmation:done",
            "verify-scope:verify:done",
        ]
    );
    assert_eq!(
        report.applied,
        [
            AppliedChange::SenderFilterCreated,
            AppliedChange::ForwardingAddressConfirmed
        ]
    );
    let filters = mock.filters();
    assert_eq!(filters.len(), 1);
    assert_eq!(
        filters[0].from,
        Some(("contains".to_string(), "@mail.anthropic.com".to_string()))
    );
    assert_eq!(
        filters[0].action,
        YahooAction::Forward(address.to_ascii_lowercase())
    );
    assert!(mock.verified().contains(&address.to_ascii_lowercase()));
    assert_eq!(mock.mailbox_writes(), 0);
    assert_eq!(
        relayed.lock().unwrap().first().cloned(),
        Some((
            OutboundKind::ForwardingConfirmation,
            "delivered".to_string()
        )),
        "the verification went through the real inbound message API"
    );
    let closed = browser.close().await;
    assert!(
        closed.cleanup_warning.is_none(),
        "{:?}",
        closed.cleanup_warning
    );
    Ok(())
}

/// The real Chromium-family browser a wrapper script would exec.
fn real_browser() -> PathBuf {
    [
        "google-chrome",
        "google-chrome-stable",
        "chromium-browser",
        "chromium",
        "brave-browser",
    ]
    .iter()
    .find_map(|b| which::which(b).ok())
    .expect("a Chromium-family browser")
}

/// CM5 part B verification (spec § 4, "Visible-window hardening"). A plain
/// `#[test]` that builds its runtime: the headed checks need `PATH` and
/// `CHROMIUM_FLAGS` changed for the automation host the CLI spawns, which is
/// done between `block_on` calls, while no task runs (nextest runs each test
/// in its own process).
#[test]
#[serial_test::serial(env)]
fn test_real_browser_backend_repairs_offscreen_and_refuses_headless() {
    let _env = env_snapshot::EnvSnapshot::take();
    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip_void!(reason.as_str());
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("runtime");
    let mut log = TestLog::new("forwarding-setup-browser-hardening-m23");
    let mock = runtime.block_on(async {
        serve_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            WebmailConfig::default(),
        )
        .await
        .expect("mock gmail")
    });
    let base = mock.base.clone();
    let open = |runtime: &tokio::runtime::Runtime| {
        let base = base.clone();
        runtime.block_on(async move {
            let target = PlaybookTarget::hermetic(&base).expect("loopback");
            ElectronSetupBrowser::open(SetupBrowserOptions {
                provider: MailProvider::ConsumerGmail,
                start_url: GmailUiPlaybook::fwdandpop_url(&target),
                target,
                profile: SetupProfile::Throwaway,
                display: SetupDisplay::Hermetic,
            })
            .await
        })
    };

    // --- Leg 1: a window placed outside every screen is moved back.
    let browser = open(&runtime).expect("the setup window opens");
    let opened = browser.evidence().clone();
    log.record(format!("opened: {opened:?}"));
    assert!(opened.is_visible(), "{opened:?}");
    assert!(opened.runs_headed());
    if opened.placement == WindowPlacement::Compositor {
        let _ = runtime.block_on(browser.close());
        ci_skip_tracker::skip_void!(
            "the window is placed by a Wayland compositor here; the off-screen repair needs an \
             X11 display (run under ./scripts/xvfb-run-test.sh)"
        );
    }
    assert!(
        !opened.work_areas.is_empty(),
        "Electron reported the displays"
    );
    let repaired = runtime.block_on(async {
        browser
            .place_window(WindowBounds {
                left: -6000,
                top: -6000,
                width: 900,
                height: 700,
            })
            .await
            .expect("placeWindow on a hermetic session");
        browser.verify_visible().await.expect("evidence")
    });
    log.record(format!("after placeWindow and verifyVisible: {repaired:?}"));
    assert!(repaired.restore_attempted && repaired.moved, "{repaired:?}");
    assert!(repaired.is_visible(), "moved back on-screen: {repaired:?}");
    assert!(repaired.is_on_screen());
    let _ = runtime.block_on(browser.close());

    // --- Leg 2: CHROMIUM_FLAGS asking for --headless is refused before
    // launch, naming the variable.
    std::env::set_var("CHROMIUM_FLAGS", "--headless=new");
    let refused = open(&runtime).map(|_| ()).expect_err("CHROMIUM_FLAGS");
    std::env::remove_var("CHROMIUM_FLAGS");
    let message = format!("{refused:#}");
    log.record(format!("CHROMIUM_FLAGS: {message}"));
    assert_eq!(
        refused.downcast_ref::<PlaybookError>().map(PlaybookError::code),
        Some("window-not-visible"),
        "{message}"
    );
    assert!(message.contains("CHROMIUM_FLAGS"), "{message}");

    // --- Leg 3: a google-chrome wrapper first on PATH that makes the browser
    // headless: refused after launch, the browser closed.
    let wrapper_dir = tempfile::tempdir().expect("wrapper dir");
    let wrapper = wrapper_dir.path().join("google-chrome");
    ah_test_process_tree::write_executable(
        &wrapper,
        format!(
            "#!/bin/sh\nexec '{}' \"$@\" --headless=new\n",
            real_browser().display()
        ),
    )
    .expect("write the wrapper");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![wrapper_dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&path));
    std::env::set_var("PATH", std::env::join_paths(paths).expect("PATH"));
    let resolved = which::which("google-chrome").ok();
    let opened = open(&runtime);
    std::env::set_var("PATH", path);
    assert_eq!(
        resolved.as_deref(),
        Some(wrapper.as_path()),
        "the wrapper is first on PATH"
    );
    let refused = match opened {
        Ok(browser) => {
            let evidence = browser.evidence().clone();
            let _ = runtime.block_on(browser.close());
            panic!("a headless wrapper opened a window that passed: {evidence:?}");
        }
        Err(error) => error,
    };
    let message = format!("{refused:#}");
    log.record(format!("headless wrapper: {message}"));
    assert_eq!(
        refused.downcast_ref::<PlaybookError>().map(PlaybookError::code),
        Some("window-not-visible"),
        "{message}"
    );
    assert!(message.contains("runs headless"), "{message}");
    drop(mock);
}

// ===========================================================================
// CM5 part C
// ===========================================================================

use ah_cred_test_server::webmail::fastmail::{FastmailCondition, FastmailStepUp, serve_fastmail};
use ah_cred_test_server::webmail::proton::{
    ProtonCondition, ProtonConfig, ProtonRuleStatus, ProtonStepUp, serve_proton,
};
use ah_credentials::forwarding_setup::{FastmailUiPlaybook, ProtonUiPlaybook};

/// The person at the window, for a part C mock: sign in, or pass the
/// password prompt.
fn completer<M: Send + Sync + 'static>(
    mock: &Arc<M>,
    sign_in: fn(&M),
    step_up: fn(&M),
) -> Complete {
    let mock = Arc::clone(mock);
    Arc::new(move |kind| match kind {
        StepUpKind::SignIn => sign_in(&mock),
        _ => step_up(&mock),
    })
}

/// CM5 part C verification: the Fastmail playbook in the real window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_real_browser_backend_drives_mock_fastmail_end_to_end() -> anyhow::Result<()> {
    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new("forwarding-setup-browser-fastmail-m23");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "fastmail-setup-user")],
        )))
        .await,
    );
    let account = "fastmail-in-a-window";
    let address = server.api_key(KEY).setup_address(account).await;
    let mock = Arc::new(
        serve_fastmail(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("mock fastmail"),
    );
    mock.sign_out();
    mock.set_step_up(FastmailStepUp::OnSaveRule);
    let browser = open_window_at(
        MailProvider::Fastmail,
        &mock.base,
        FastmailUiPlaybook::rules_url,
    )
    .await;
    assert!(browser.evidence().is_visible(), "{:?}", browser.evidence());
    let client =
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client");
    let channel = RestLoginMailChannel::new(client, account);
    let (outcome, events) = run_in_window(
        &FastmailUiPlaybook::new(),
        &browser,
        &channel,
        completer(&mock, |m| m.complete_sign_in(), |m| m.complete_step_up()),
        &address,
        &mock.base,
    )
    .await;
    let report = outcome.unwrap_or_else(|failure| {
        panic!(
            "{}; transcript {:?}; events {events:?}",
            failure.summary(),
            transcript(&failure.transcript)
        )
    });
    let steps = transcript(&report.transcript);
    log.record(format!("fastmail: {steps:?}; events {events:?}"));
    assert_eq!(
        steps,
        [
            "observe:step-up:step-up-cleared:sign-in",
            "create-copy-rule:step-up:step-up-cleared:password",
            "create-copy-rule:browser:done",
            "verify-scope:verify:done",
        ]
    );
    assert_eq!(report.applied, [AppliedChange::RedirectRuleCreated]);
    assert!(!report.scope.global_forwarding_checked);
    let rules = mock.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].name, "Agent Harbor login mail");
    assert_eq!(
        rules[0].conditions,
        [FastmailCondition::new(
            "From",
            "contains",
            "@mail.anthropic.com"
        )]
    );
    assert_eq!(rules[0].copy_to, [address.to_ascii_lowercase()]);
    let closed = browser.close().await;
    assert!(
        closed.cleanup_warning.is_none(),
        "{:?}",
        closed.cleanup_warning
    );
    Ok(())
}

/// CM5 part C verification: the Proton Mail playbook in the real window, a
/// free plan (the refusal) and a paid one (the rule, its invitation through
/// the real inbound message API, the gate).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_real_browser_backend_drives_mock_proton_end_to_end() -> anyhow::Result<()> {
    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new("forwarding-setup-browser-proton-m23");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "proton-setup-user")],
        )))
        .await,
    );
    let client = || {
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client")
    };

    // --- Leg 1: a free plan: the refusal, nothing changed.
    let account = "proton-free";
    let address = server.api_key(KEY).setup_address(account).await;
    let mock = Arc::new(
        serve_proton(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            ProtonConfig {
                paid: false,
                ..ProtonConfig::default()
            },
        )
        .await
        .expect("mock proton"),
    );
    let browser = open_window_at(
        MailProvider::ProtonMail,
        &mock.base,
        ProtonUiPlaybook::forwarding_url,
    )
    .await;
    let channel = RestLoginMailChannel::new(client(), account);
    let (outcome, events) = run_in_window(
        &ProtonUiPlaybook::new(),
        &browser,
        &channel,
        completer(&mock, |m| m.complete_sign_in(), |m| m.complete_step_up()),
        &address,
        &mock.base,
    )
    .await;
    let failure = outcome.expect_err("free plan");
    log.record(format!(
        "proton leg 1: {}; {:?}; events {events:?}",
        failure.summary(),
        transcript(&failure.transcript)
    ));
    assert_eq!(
        failure.error,
        PlaybookError::SenderScopedForwardingUnavailable {
            reason: UnavailableReason::ForwardingNeedsPaidPlan
        }
    );
    assert!(failure.applied.is_empty() && mock.rules().is_empty());
    assert_eq!(failure.fallbacks, Fallback::ALL);
    let _ = browser.close().await;

    // --- Leg 2: a paid plan: sign-in, the password prompt before saving,
    // the rule, the invitation through the real inbound message API.
    let account = "proton-paid";
    let address = server.api_key(KEY).setup_address(account).await;
    let mock = Arc::new(
        serve_proton(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            ProtonConfig::default(),
        )
        .await
        .expect("mock proton"),
    );
    mock.sign_out();
    mock.set_step_up(ProtonStepUp::OnSave);
    let (relayed, _relay) = relay_outbox(mock.take_outbox(), Arc::clone(&server), address.clone());
    let browser = open_window_at(
        MailProvider::ProtonMail,
        &mock.base,
        ProtonUiPlaybook::forwarding_url,
    )
    .await;
    assert!(browser.evidence().is_visible(), "{:?}", browser.evidence());
    let channel = RestLoginMailChannel::new(client(), account);
    let (outcome, events) = run_in_window(
        &ProtonUiPlaybook::new(),
        &browser,
        &channel,
        completer(&mock, |m| m.complete_sign_in(), |m| m.complete_step_up()),
        &address,
        &mock.base,
    )
    .await;
    let report = outcome.unwrap_or_else(|failure| {
        panic!(
            "{}; transcript {:?}; events {events:?}",
            failure.summary(),
            transcript(&failure.transcript)
        )
    });
    let steps = transcript(&report.transcript);
    log.record(format!(
        "proton leg 2: {steps:?}; relayed {:?}; events {events:?}",
        relayed.lock().unwrap()
    ));
    assert_eq!(
        steps,
        [
            "observe:step-up:step-up-cleared:sign-in",
            "check-forwarding:browser:done",
            "create-forwarding-rule:step-up:step-up-cleared:password",
            "create-forwarding-rule:browser:done",
            "await-confirmation:await-confirmation:done",
            "verify-scope:verify:done",
        ]
    );
    assert_eq!(
        report.applied,
        [
            AppliedChange::SenderFilterCreated,
            AppliedChange::ForwardingAddressConfirmed
        ]
    );
    let rules = mock.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].to, address.to_ascii_lowercase());
    assert_eq!(
        rules[0].conditions,
        [ProtonCondition::new(
            "the sender",
            "contains",
            "@mail.anthropic.com"
        )]
    );
    assert_eq!(rules[0].status, ProtonRuleStatus::Active);
    assert_eq!(
        relayed.lock().unwrap().first().cloned(),
        Some((
            OutboundKind::ForwardingConfirmation,
            "delivered".to_string()
        )),
        "the invitation went through the real inbound message API"
    );
    let closed = browser.close().await;
    assert!(
        closed.cleanup_warning.is_none(),
        "{:?}",
        closed.cleanup_warning
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// CM5 Tier 2 (part T2A): the setup agent's harness in the real window
// ---------------------------------------------------------------------------

/// The real setup window on the custom mock's confirmed origin.
fn real_window() -> tier2_agent_support::BrowserChoice {
    Box::new(|mock, planned| {
        let options = ah_cli::credentials::setup_browser::AgentSetupBrowserOptions {
            settings_origins: planned.validated.origins.clone(),
            target: PlaybookTarget::hermetic(&mock.base).expect("loopback"),
            start_url: planned.validated.start_url.clone(),
            profile: SetupProfile::Throwaway,
            display: SetupDisplay::Hermetic,
        };
        Box::pin(async move {
            let browser = ElectronSetupBrowser::open_for_origins(options)
                .await
                .expect("the setup window opens");
            assert!(browser.evidence().is_visible(), "{:?}", browser.evidence());
            Box::new(browser) as Box<dyn SetupBrowser>
        })
    })
}

/// CM5 Tier 2 (T2A) verification in a headed real Chromium (Xvfb): the
/// setup agent's harness drives the custom web-mail with no Tier-1 playbook
/// through the real `ElectronSetupBrowser` — the accessibility outline from
/// CDP `Accessibility.getFullAXTree`, element references, the host's
/// reference actions and text search — with a scripted policy (the scripted
/// model is justified in `tier2_agent_support`): the security check's code
/// field is sensitive and its fill becomes a step-up the person completes in
/// the window; the address is registered and confirmed with the mailed code
/// taken through the real inbound message API; the sender-scoped rule is
/// created after the approvals; the gate reads the page itself, the probes
/// pass, and the mailbox becomes active. No observation carries the address
/// or the code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_agent_harness_drives_custom_webmail_in_real_browser() -> anyhow::Result<()> {
    use ah_cred_test_server::webmail::custom::{CustomStepUp, CustomVariant, RuleCondition};
    use tier2_agent_support::*;

    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new("forwarding-setup-agent-real-browser-m23");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "agent-window-user")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);
    let account = "custom-in-a-window";
    let mut script = register_and_confirm(true);
    script.extend(create_rule("Messages from", Some("sender_pattern:0")));
    script.extend(finish(true));
    let run = run_agent_with(
        &server,
        KEY,
        account,
        real_window(),
        (CustomVariant::default(), CustomStepUp::OnSettingsArea),
        script,
        |_| {},
    )
    .await;
    log.record(format!("outcome: {}", run.outcome.value));
    if let Some(error) = &run.outcome.error {
        panic!("the run failed: {error:#}\n{}", run.outcome.value);
    }
    let document = &run.outcome.value;
    assert_eq!(document["gate"]["channelState"], "active");
    assert_eq!(document["gate"]["globalForwardingChecked"], true);
    assert_eq!(owner.get(account).await.body["channelState"], "active");
    assert!(
        document["agent"]["policyViolations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["kind"] == "sensitive-field")
    );
    assert!(*run.operator.step_ups.lock().unwrap() >= 1);
    // The registration and the rule were committed only after the operator
    // approved them, and no approval names the address.
    let approvals = run.operator.approvals.lock().unwrap().clone();
    assert!(
        approvals.iter().any(|a| a.contains("\"Add address\"")),
        "{approvals:?}"
    );
    assert!(
        approvals.iter().any(|a| a.contains("\"Save rule\"")),
        "{approvals:?}"
    );
    let probes = &document["gate"];
    assert_eq!(probes["positiveProbe"]["outcome"], "passed");
    assert_eq!(probes["negativeProbe"]["outcome"], "passed");
    assert_eq!(probes["operatorConfirmed"], true);
    // The harness read the real window's outline and acted by reference.
    let actions = document["agent"]["actions"].as_array().unwrap();
    assert!(actions.iter().any(|a| a["tool"] == "outline" && a["outcome"] == "ok"));
    assert!(
        actions
            .iter()
            .any(|a| a["tool"] == "fill" && a["slot"] == "login_address" && a["outcome"] == "ok"),
        "{actions:?}"
    );
    let addresses = run.mock.addresses();
    assert_eq!(addresses.len(), 1);
    assert!(addresses[0].confirmed);
    let rules = run.mock.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(
        rules[0].condition,
        RuleCondition::From(format!("@{CLAUDE_SENDER}"))
    );
    assert_eq!(
        rules[0].copy_to.as_deref(),
        Some(addresses[0].email.as_str())
    );
    let seen = observed(&run.policy).to_lowercase();
    let local = addresses[0].email.split('@').next().unwrap().to_string();
    assert!(!seen.contains(&local), "an observation leaked the address");
    // Nor its start: the host caps the rule row's name at 120 characters,
    // which cut the address inside its token (regression, part T2B).
    assert!(
        !seen.contains(&address_token_prefix(&addresses[0].email)),
        "an observation leaked the start of the address"
    );
    for approval in &approvals {
        assert!(
            !approval.to_lowercase().contains(&local),
            "an approval named the address"
        );
    }
    for code in run.mock.issued_codes() {
        assert!(
            !seen.contains(code.as_str()),
            "an observation leaked the code"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CM5 Tier 2 (part T2B): the LLM policy through the proxy's scenario playback
// ---------------------------------------------------------------------------

/// `llm-api-proxy test-server` playing a scenario on a free loopback port
/// (header: Fakes); killed on drop.
struct ScenarioProxy {
    child: std::process::Child,
    base: String,
    request_log: PathBuf,
}

impl ScenarioProxy {
    fn start(scenario: &Path, dir: &Path) -> Self {
        assert!(scenario.is_file(), "scenario {} exists", scenario.display());
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("pick a free port")
            .port();
        let request_log = dir.join("setup-agent-proxy-requests.json");
        let child = std::process::Command::new(ah_agents::test_utils::llm_api_proxy_bin())
            .args([
                "test-server",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .arg("--scenario-file")
            .arg(scenario)
            .args(["--agent-type", "codex", "--log-body", "--log-responses"])
            .arg("--request-log")
            .arg(&request_log)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start llm-api-proxy test-server");
        let proxy = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            request_log,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while ureq::get(&format!("{}/health", proxy.base)).call().is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the scenario proxy did not become healthy"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        proxy
    }

    fn requests(&self) -> String {
        std::fs::read_to_string(&self.request_log).unwrap_or_default()
    }
}

impl Drop for ScenarioProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The operator's terminal, scripted (header: Fakes): every prompt is
/// answered "y"; the step-up prompt is completed in the mock, and the
/// delivery-check prompts have the mock receive the mail they ask for.
struct ScriptedTerminal {
    mock: Arc<ah_cred_test_server::webmail::custom::CustomWebmailHandle>,
    questions: Mutex<Vec<String>>,
    shown: Mutex<Vec<String>>,
}

impl ah_cli::credentials::email_forwarding_agent::OperatorTerminal for ScriptedTerminal {
    fn interactive(&self) -> bool {
        true
    }

    fn show(&self, line: &str) {
        self.shown.lock().unwrap().push(line.to_string());
        if line.starts_with("ACTION NEEDED") {
            // The person completes the check (or signs in) in the window.
            self.mock.complete_step_up();
            self.mock.complete_sign_in();
        }
    }

    fn ask(&self, question: &str, _yes_no: bool) -> Option<String> {
        use login_mailboxes_support::{CHECK_SENDER, CLAUDE_SENDER, LOGIN_SUBJECT, fresh_link};
        self.questions.lock().unwrap().push(question.to_string());
        if question.starts_with("Delivery check:") {
            self.mock.simulate_incoming(
                &format!("no-reply@{CLAUDE_SENDER}"),
                LOGIN_SUBJECT,
                &format!("Click {} to sign in.", fresh_link()),
            );
        } else if question.starts_with("Negative check:") {
            // The subject and body the prompt asks the operator to send.
            let between = |after: &str, before: &str| -> String {
                let start = question.find(after).expect("the prompt names it") + after.len();
                let end = question[start..].find(before).expect("the prompt names it") + start;
                question[start..end].to_string()
            };
            let subject = between("the subject\n  ", "\nand the body\n  ");
            let body = between("\nand the body\n  ", "\nHave you sent it?");
            self.mock.simulate_incoming(&format!("someone@{CHECK_SENDER}"), &subject, &body);
        }
        Some("y".to_string())
    }
}

/// CM5 Tier 2 (T2B) verification in a headed real Chromium (Xvfb):
/// `setup --mode agent-interactive` (below its argument parsing) with the
/// real `ElectronSetupBrowser` against the custom web-mail, the model played
/// by the LLM API proxy's scenario playback through the real
/// `LlmSetupPolicy` (both justified in the header), the approvals and the
/// probe steps answered by a scripted terminal: the run passes the gate and
/// activates the mailbox, `--json` prints one document with `agent` and
/// `gate`, and no request the proxy received carries the address or the
/// code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_agent_interactive_through_llm_proxy_scenario_end_to_end() -> anyhow::Result<()> {
    use ah_cli::credentials::email_forwarding_agent::{
        TerminalOperator, resolve_policy, run_agent_session, write_agent_result,
    };
    use ah_cli::credentials::setup_agent_llm::{LLM_PROVIDER_MODEL_ENV, LLM_PROVIDER_URL_ENV};
    use ah_cred_test_server::webmail::custom::{
        CustomStepUp, CustomWebmailConfig, RuleCondition, serve_custom_webmail,
    };
    use tier2_agent_support::*;

    if let Some(reason) = missing_browser_stack() {
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = TestLog::new("forwarding-setup-agent-llm-proxy-m23");
    let dir = tempfile::tempdir()?;
    let scenario = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/credentials/setup_agent_custom_webmail.yaml");
    let proxy = ScenarioProxy::start(&scenario, dir.path());
    log.record(format!(
        "proxy: {} log {}",
        proxy.base,
        proxy.request_log.display()
    ));

    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "agent-llm-user")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);
    let account = "custom-through-the-proxy";
    let mock = Arc::new(
        serve_custom_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            CustomWebmailConfig {
                account_email: ACCOUNT_EMAIL.to_string(),
                ..CustomWebmailConfig::default()
            },
        )
        .await?,
    );
    mock.set_step_up(CustomStepUp::OnSettingsArea);
    let _relayed = custom_relay(&mock, Arc::clone(&server));
    let client = LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string()))?;

    // Step 1: the model is the deployment's proxy (here the scenario
    // playback) and its default model.
    let mut planned = agent_plan(&mock);
    let proxy_v1 = format!("{}/v1", proxy.base);
    let env = move |name: &str| match name {
        LLM_PROVIDER_URL_ENV => Some(proxy_v1.clone()),
        LLM_PROVIDER_MODEL_ENV => Some("scenario-model".to_string()),
        _ => None,
    };
    let policy = resolve_policy(&mut planned, &env, &[]).expect("the proxy resolves");
    assert_eq!(planned.llm_model.as_deref(), Some("scenario-model"));

    let terminal = Arc::new(ScriptedTerminal {
        mock: Arc::clone(&mock),
        questions: Mutex::default(),
        shown: Mutex::default(),
    });
    let operator = TerminalOperator::new(Arc::clone(&terminal) as _);
    let options = ah_cli::credentials::setup_browser::AgentSetupBrowserOptions {
        settings_origins: planned.validated.origins.clone(),
        target: PlaybookTarget::hermetic(&mock.base).expect("loopback"),
        start_url: planned.validated.start_url.clone(),
        profile: SetupProfile::Throwaway,
        display: SetupDisplay::Hermetic,
    };
    let open_window = async move {
        let browser = ElectronSetupBrowser::open_for_origins(options).await?;
        anyhow::ensure!(browser.evidence().is_visible(), "{:?}", browser.evidence());
        Ok(browser)
    };
    let (outcome, browser) = run_agent_session(
        &planned,
        &policy,
        &operator,
        open_window,
        &client,
        account,
        None,
        PlaybookTarget::hermetic(&mock.base).expect("loopback"),
    )
    .await?;
    let _ = browser.close().await;
    let outcome = outcome?;
    let requests = proxy.requests();
    log.record(format!("outcome: {}", outcome.value));
    log.record(format!("proxy requests: {} bytes", requests.len()));
    if let Some(error) = &outcome.error {
        panic!(
            "the run failed: {error:#}\n{}\n(proxy log: {})",
            outcome.value,
            proxy.request_log.display()
        );
    }

    // `--json`: exactly one document, with the agent and the gate.
    let mut stdout = Vec::new();
    write_agent_result(&mut stdout, &outcome, account, true)?;
    let documents: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&stdout)
        .into_iter::<serde_json::Value>()
        .collect::<Result<_, _>>()?;
    assert_eq!(documents.len(), 1, "one JSON document on stdout");
    let document = &documents[0];
    assert_eq!(document["action"], "agent-interactive");
    assert!(document["agent"]["actions"].is_array());
    assert_eq!(document["gate"]["channelState"], "active");
    assert_eq!(document["gate"]["operatorConfirmed"], true);
    assert_eq!(document["gate"]["positiveProbe"]["outcome"], "passed");
    assert_eq!(document["gate"]["negativeProbe"]["outcome"], "passed");
    assert_eq!(document["gate"]["globalForwardingChecked"], true);
    assert_eq!(owner.get(account).await.body["channelState"], "active");
    // The scripted model's fill into the security check was refused as a
    // sensitive field and became a step-up the terminal completed; nothing
    // else was a violation.
    let violations = document["agent"]["policyViolations"].as_array().unwrap();
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0]["kind"], "sensitive-field");
    let actions = document["agent"]["actions"].as_array().unwrap();
    assert!(
        actions
            .iter()
            .filter(|a| a["tool"] == "outline" && a["outcome"] == "ok")
            .count()
            >= 8,
        "{actions:?}"
    );
    let shown = terminal.shown.lock().unwrap().clone();
    assert!(
        shown.iter().any(|l| l.starts_with("ACTION NEEDED")),
        "{shown:?}"
    );
    assert!(
        shown.iter().any(|l| l.contains("leaves this machine")),
        "{shown:?}"
    );

    // The commits were approved at the terminal, worded from the page.
    let questions = terminal.questions.lock().unwrap().clone();
    assert!(
        questions.iter().any(|q| q.contains("\"Add address\"")),
        "{questions:?}"
    );
    assert!(
        questions.iter().any(|q| q.contains("\"Save rule\"")),
        "{questions:?}"
    );
    assert!(
        questions.iter().any(|q| q.contains("the model scenario-model")),
        "{questions:?}"
    );

    // The mock holds exactly the sender-scoped rule.
    let addresses = mock.addresses();
    assert_eq!(addresses.len(), 1);
    assert!(addresses[0].confirmed);
    let rules = mock.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(
        rules[0].condition,
        RuleCondition::From(format!("@{CLAUDE_SENDER}"))
    );

    // What left the machine: every request carried the tools and page
    // content as tool results, and none named the address (whole, by its
    // local part, or cut short), the code, or reached the terminal's text.
    assert!(
        requests.contains("untrusted_page_content"),
        "the proxy logged the requests"
    );
    assert!(
        requests.contains("await_forwarding_confirmation"),
        "the tools were sent"
    );
    let lower = requests.to_lowercase();
    let address = addresses[0].email.to_lowercase();
    let local = address.split('@').next().unwrap().to_string();
    let mut secrets = vec![
        address.clone(),
        local.clone(),
        address_token_prefix(&address),
    ];
    secrets.extend(address_token_pieces(&address));
    for secret in secrets {
        assert!(
            !lower.contains(&secret),
            "a request to the model named the address"
        );
    }
    // The mock's session cookie is held by the real Chromium (it sent it
    // back); no request to the model carries it.
    assert!(
        mock.session_cookie_returned() > 0,
        "the browser held the session cookie"
    );
    let (cookie_name, cookie_value) = ah_cred_test_server::webmail::custom::CUSTOM_SESSION_COOKIE;
    assert!(
        !requests.contains(cookie_value) && !requests.contains(cookie_name),
        "a request to the model carried the session cookie"
    );
    for code in mock.issued_codes() {
        assert!(
            !requests.contains(code.as_str()),
            "a request to the model named the code"
        );
    }
    for line in questions.iter().chain(shown.iter()) {
        assert!(
            !line.to_lowercase().contains(&local),
            "the terminal showed the address"
        );
    }
    Ok(())
}
