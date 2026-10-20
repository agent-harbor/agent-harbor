// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

//! Credential-Automation M23 (CM5 part A2): the production visible-window
//! browser backend, end to end (`specs/Email-Login-Link-Forwarding.md` § 4,
//! "Visible-window browser backend" and "Testing the browser backend").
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
//!
//! When the browser stack (the built Electron automation host or a
//! Chromium-family browser) is missing, the test reports a skip through the
//! skip tracker; it never passes silently. Every fixture value is invented.

#[path = "../../ah-rest-server/tests/inbound_email_support/mod.rs"]
mod inbound_email_support;
#[path = "../../ah-rest-server/tests/login_mailboxes_support/mod.rs"]
mod login_mailboxes_support;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::credentials::email_forwarding::{LoginMailboxClient, RestLoginMailChannel, ServerAuth};
use ah_cli::credentials::setup_browser::{
    ElectronSetupBrowser, SetupBrowserOptions, SetupDisplay, SetupProfile,
};
use ah_cred_test_server::webmail::{
    OutboundKind, StepUpTrigger, WebmailConfig, WebmailHandle, serve_webmail,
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
    let relayed: Relayed = Arc::default();
    let mut outbox = mock.take_outbox();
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

/// The operator (header: Fakes).
struct Operator {
    mock: Arc<WebmailHandle>,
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
                let mock = Arc::clone(&self.mock);
                let kind = prompt.kind;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    match kind {
                        StepUpKind::SignIn => mock.complete_sign_in(),
                        _ => mock.complete_step_up(),
                    }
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
        mock: Arc::clone(&mock),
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
        mock: Arc::clone(&mock),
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
fn test_real_browser_backend_runs_in_a_locked_browser_profile() {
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
        mock: Arc::clone(&mock),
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
