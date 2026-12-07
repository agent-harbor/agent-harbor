// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launcher's registration of its session's connector record, end to end
//! through the real `ah agent start` (platform
//! `specs/Third-Party-Web-Integration.md` § "Department SaaS connector hosts
//! through the out-of-uid broker", rule 5 first bullet and decision 21;
//! Department SaaS Connectors M8 slice E2b).
//!
//! What each test pins:
//!
//! - `a_direct_launch_under_a_third_party_grant_is_refused_before_the_agent_starts`:
//!   "A launch with no token, which includes an `ah agent start` run directly
//!   by a person, cannot register, and under a third-party grant it is refused
//!   before the agent starts". The refusal names its id, the stand-in agent
//!   never ran, and the same launch without the grant starts it.
//! - `a_launch_registers_its_record_with_its_token_before_the_agent_starts`:
//!   a launch handed a token over the launch-secrets descriptor registers its
//!   record with the server, which already holds it when the launch reaches
//!   the point where it spawns its agent (the launch waits there until the
//!   test has looked), the record is the one an approved call reads, and the
//!   token is spent. Under a grant the record is the third-party one, and that
//!   launch reaches the spawn point too.
//! - `a_launch_whose_registration_fails_is_refused_under_a_grant_only`: a
//!   server that cannot be reached, or that refuses the token, refuses a launch
//!   under a grant before the agent starts; without a grant the launch is
//!   unaffected.
//!
//! What is real: the `ah` binary this crate builds, run as a person or a
//! server runs it, against an `AH_HOME` and a daemon of the test's own
//! (`common/private_daemon.rs`); the launch-secrets descriptor the server's
//! executor hands a launch (`ah_proc_contain::launch_secrets`, a real pipe);
//! the REST server the launch registers with, its router, every middleware
//! layer and its database ([`RestHarness`]); the token minted with the
//! server's own function, as its executor mints one when it places a session.
//!
//! What is a stand-in, and why: **the agent** is a shell script behind the
//! production `AH_CLAUDE_BINARY` seam, as in `session_handles_launch`. It
//! records that it started and then waits for the test. No model, credential
//! or network is involved.
//!
//! **The spawn point** is the launcher's debug-build test seam
//! `AH_TEST_HOLD_BEFORE_SPAWN_UNTIL` (as in
//! `stop_signal_git_worktree_cleanup`): the launch marks that it has reached
//! the point right before it spawns its agent (and, under a grant, before its
//! LLM proxy starts), and waits there until the test releases it. "Registered
//! before the agent starts" is read off the server at that point, and
//! "refused before the agent starts" is that the launch never reached it.
//!
//! The launches under a grant pass the third-party policy floor with the
//! configuration `tpwi_m17_policy_floor` uses for its positive control, so the
//! refusal they meet is this slice's and not the floor's. A launch under a
//! grant that gets past this slice is refused later today, when its LLM proxy
//! starts: the proxy takes raw-body capture from `--agent` and refuses it
//! under a grant (`ahr_raw_body_capture_forbidden`), and no configuration key
//! reaches that decision. That later refusal stops the agent as well, so
//! under a grant "the agent never started" alone would not tell this slice's
//! refusal from it. What tells them apart is the spawn point, which comes
//! before the proxy: a launch under a grant that registers reaches it (the
//! positive control in
//! `a_launch_registers_its_record_with_its_token_before_the_agent_starts`),
//! and a launch this slice refuses never does, besides naming the refusal by
//! its id.
//!
//! Each test writes one log under `target/test-logs/session-registration-launch/`
//! and names it on failure.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_extensions::approved_call::{
    ApprovedCallSession, SessionConnectorRecord, SessionTrustClassId,
};
use ah_local_db::TenantContext;
use ah_proc_contain::launch_secrets::{self, LaunchSecrets, SessionRegistration};
use ah_rest_server::session_connector_record::{
    Registration, approved_call_session, mint_registration_token, register_with_token,
};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use failure_log::FailureLog;
use private_daemon::PrivateDaemon;

const SUITE: &str = "session-registration-launch";

/// The refusal ids `ah agent start` prints (`agent::start_session_registration`).
const TOKEN_MISSING: &str = "session_registration_token_missing";
const REGISTRATION_FAILED: &str = "session_registration_failed";

/// How long a launch, or an agent starting, may take on a loaded host.
const DEADLINE: Duration = Duration::from_secs(180);

/// The user scope of `tpwi_m17_policy_floor`'s positive control.
const SECURE_USER_CONFIG: &str = r#"
[sandbox]
mode = "static"
debug = false
allow-network = false
rw-paths = []
overlay-paths = []

[secret-shielding]
mode = "strict"

[monitoring]
profile = "third_party_no_store"
plaintext-artifacts = false
"#;

/// The repository scope of the same control: every key the floor pins, at
/// the value it requires.
fn benign_repo_config() -> String {
    format!(
        r#"
[sandbox]
mode = "static"
profile = "{}"
debug = false
allow-network = false

[secret-shielding]
mode = "strict"

[[secret-shielding.secrets]]
from-files = [".env"]

[monitoring]
profile = "third_party_no_store"
plaintext-artifacts = false

[session]
trust-class = "third-party-no-store"
"#,
        ah_config_types::policy_floor::THIRD_PARTY_SANDBOX_PROFILE
    )
}

/// One isolated machine: an `AH_HOME` with its daemon, a git checkout whose
/// configuration passes the third-party policy floor, and the stand-in agent.
struct Machine {
    tmp: tempfile::TempDir,
    repo: PathBuf,
    /// The stand-in agent appends a line here when it starts.
    started: PathBuf,
    /// The stand-in agent exits once this exists.
    release: PathBuf,
    /// The launch waits at its spawn point until this exists, after creating
    /// [`Self::spawn_point_marker`] (`AH_TEST_HOLD_BEFORE_SPAWN_UNTIL`).
    spawn_point_release: PathBuf,
    agent: PathBuf,
    daemon: PrivateDaemon,
}

/// How a launch went: its output, and what the test saw at its spawn point.
struct Launched {
    output: Output,
    agent_started: bool,
    /// Whether the launch reached the point where it spawns its agent.
    reached_spawn_point: bool,
    /// What an approved call of the session read while the launch waited at
    /// its spawn point, before any agent was spawned.
    seen_at_spawn_point: Option<ApprovedCallSession>,
}

impl Machine {
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("e2b").tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        init_repo(&repo);
        std::fs::create_dir_all(repo.join(".agents")).expect("create .agents");
        std::fs::write(
            repo.join(".agents").join("config.toml"),
            benign_repo_config(),
        )
        .expect("write the repository configuration");
        let home = root.join("h");
        std::fs::create_dir_all(&home).expect("create AH_HOME");
        std::fs::write(home.join("config.toml"), SECURE_USER_CONFIG)
            .expect("write the user configuration");
        let started = root.join("started");
        let release = root.join("release");
        let spawn_point_release = root.join("spawn-point");
        let agent = root.join("bin").join("claude");
        std::fs::create_dir_all(agent.parent().unwrap()).expect("create bin dir");
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 echo started >> '{started}'\n\
                 i=0\n\
                 while [ ! -e '{release}' ] && [ $i -lt 900 ]; do sleep 0.2; i=$((i+1)); done\n\
                 exit 0\n",
                started = started.display(),
                release = release.display(),
            ),
        )
        .expect("write the stand-in agent");
        let daemon = PrivateDaemon::new(&home);
        Self {
            tmp,
            repo,
            started,
            release,
            spawn_point_release,
            agent,
            daemon,
        }
    }

    fn agent_started(&self) -> bool {
        self.started.exists()
    }

    /// What the launcher creates when it reaches its spawn point.
    fn spawn_point_marker(&self) -> PathBuf {
        let mut marker = self.spawn_point_release.clone().into_os_string();
        marker.push(".held");
        PathBuf::from(marker)
    }

    fn reached_spawn_point(&self) -> bool {
        self.spawn_point_marker().exists()
    }

    /// `ah agent start` as a person runs it, or as a server's executor runs
    /// it when `registration` is handed over the launch-secrets descriptor.
    /// Under `grant` the launch carries the third-party grant marker and keeps
    /// the sandbox and monitoring the floor requires; without it, it runs the
    /// stand-in agent unsandboxed. While the launch waits at its spawn point,
    /// before it spawns anything of the agent's, `observe` is asked what it
    /// sees; then the launch is released, and so is the agent once it starts.
    fn launch(
        &self,
        grant: bool,
        registration: Option<&SessionRegistration>,
        observe: impl FnOnce() -> Option<ApprovedCallSession>,
        log: &mut FailureLog,
        label: &str,
    ) -> Launched {
        let _ = std::fs::remove_file(&self.started);
        let _ = std::fs::remove_file(&self.release);
        let _ = std::fs::remove_file(&self.spawn_point_release);
        let _ = std::fs::remove_file(self.spawn_point_marker());
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command.args(["agent", "start", "--agent", "claude", "--non-interactive"]);
        if !grant {
            command.arg("--no-monitoring");
        }
        command
            .args(["--working-copy", "in-place", "--prompt", "say something"])
            .arg("--cwd")
            .arg(&self.repo)
            .current_dir(&self.repo)
            .env("AH_CLAUDE_BINARY", &self.agent)
            .env("HOME", self.tmp.path())
            .env("XDG_CONFIG_HOME", self.tmp.path().join("xdg-config"))
            .env("XDG_DATA_HOME", self.tmp.path().join("xdg-data"))
            .env("XDG_CACHE_HOME", self.tmp.path().join("xdg-cache"))
            // A stand-in key: the stand-in agent never calls a provider, but
            // a non-interactive Claude launch refuses to start without one.
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_LEVEL", "error")
            .env("AH_TEST_HOLD_BEFORE_SPAWN_UNTIL", &self.spawn_point_release)
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_DETACHED_CHILD")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_RECORD_OUT_FILE")
            .env_remove("IN_AGENT_SHELL")
            .env_remove(launch_secrets::FD_ENV)
            .env_remove(launch_secrets::SOCKET_ENV)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if grant {
            command.env("AH_THIRD_PARTY_GRANT", "1");
        } else {
            command.env_remove("AH_THIRD_PARTY_GRANT");
        }
        self.daemon.configure(&mut command);
        // The server's executor hands the token exactly so
        // (`ah_core::agent_executor::process`): a pipe, inherited by this one
        // command and named by `AH_LAUNCH_SECRETS_FD`.
        let descriptor: Option<OwnedFd> = registration.map(|registration| {
            let values = LaunchSecrets {
                session_registration: Some(registration.clone()),
                ..Default::default()
            };
            let read = launch_secrets::open_descriptor(&values).expect("open the descriptor");
            launch_secrets::attach_descriptor(&mut command, &read);
            read
        });
        let mut child = command.spawn().expect("start ah agent start");
        drop(descriptor);
        let deadline = Instant::now() + DEADLINE;
        let mut observe = Some(observe);
        let mut seen_at_spawn_point = None;
        loop {
            if child.try_wait().expect("poll the launch").is_some() {
                break;
            }
            if self.reached_spawn_point() {
                if let Some(observe) = observe.take() {
                    assert!(
                        !self.agent_started(),
                        "the agent started before the launch's spawn point"
                    );
                    seen_at_spawn_point = observe();
                    std::fs::write(&self.spawn_point_release, b"go").expect("release the launch");
                }
            }
            if self.agent_started() {
                std::fs::write(&self.release, b"go").expect("release the agent");
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = std::fs::write(&self.spawn_point_release, b"go");
        let _ = std::fs::write(&self.release, b"go");
        let output = child.wait_with_output().expect("collect the launch's output");
        log.output(label, &output);
        Launched {
            output,
            agent_started: self.agent_started(),
            reached_spawn_point: self.reached_spawn_point(),
            seen_at_spawn_point,
        }
    }
}

fn init_repo(root: &Path) {
    std::fs::create_dir_all(root).expect("create repo");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet", "-b", "main", "."]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("README.md"), "scratch\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "init"]);
}

/// Where the failing test's log is, for an assertion message.
fn logged(log: &FailureLog) -> String {
    format!("log: {}", log.path().display())
}

fn stderr(launched: &Launched) -> String {
    String::from_utf8_lossy(&launched.output.stderr).into_owned()
}

/// A server, one of its sessions, and a registration token minted for it.
struct Server {
    harness: RestHarness,
    runtime: tokio::runtime::Runtime,
}

impl Server {
    fn start() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime");
        let harness = runtime.block_on(RestHarness::start(Arc::new(TestTaskController::new())));
        Self { harness, runtime }
    }

    /// A new session of the server and the token its executor would hand
    /// that session's launcher.
    fn session_with_token(&self) -> SessionRegistration {
        self.runtime.block_on(async {
            let session_id = self.harness.create_session().await;
            let token = mint_registration_token(
                &self.harness.db,
                ah_local_db::DEFAULT_TENANT_ID,
                &session_id,
            )
            .await
            .expect("mint a registration token");
            SessionRegistration {
                server_url: format!("{}/api/v1", self.harness.rest_url),
                session_id,
                token,
            }
        })
    }

    /// What an approved call of `session` would be planned with.
    fn seen_by_an_approved_call(&self, session: &str) -> ApprovedCallSession {
        self.runtime
            .block_on(approved_call_session(
                &self.harness.db,
                &TenantContext::default(),
                Some(session),
                false,
            ))
            .expect("the record reads back")
    }

    /// Whether `registration`'s token is still outstanding: presenting it
    /// spends it, so this is asked only once a test is done with it.
    fn token_still_registers(&self, registration: &SessionRegistration) -> bool {
        let record = SessionConnectorRecord {
            trust_class: SessionTrustClassId::TrustedLocal,
            third_party_grant: false,
            frozen_bindings: Vec::new(),
        };
        self.runtime
            .block_on(register_with_token(
                &self.harness.db,
                &registration.session_id,
                &registration.token,
                &record,
            ))
            .expect("the registration is answered")
            != Registration::InvalidToken
    }
}

fn unregistered() -> ApprovedCallSession {
    ApprovedCallSession::Unregistered {
        server_under_third_party_grant: false,
    }
}

fn registered(trust_class: SessionTrustClassId, grant: bool) -> ApprovedCallSession {
    ApprovedCallSession::Registered {
        record: SessionConnectorRecord {
            trust_class,
            third_party_grant: grant,
            frozen_bindings: Vec::new(),
        },
    }
}

/// An address on which nothing listens: a port bound and released.
fn unreachable_server_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    drop(listener);
    format!("http://127.0.0.1:{port}/api/v1")
}

#[test]
fn a_direct_launch_under_a_third_party_grant_is_refused_before_the_agent_starts() {
    let mut log = FailureLog::new(SUITE, "direct-launch-under-a-grant");
    let machine = Machine::new();

    let refused = machine.launch(true, None, || None, &mut log, "under a grant, no token");
    let text = stderr(&refused);
    assert!(
        !refused.output.status.success(),
        "a direct launch under a grant must be refused; {}",
        logged(&log)
    );
    assert!(
        text.contains(TOKEN_MISSING) && text.contains("AH_THIRD_PARTY_GRANT"),
        "the refusal names its id and the grant: {text}; {}",
        logged(&log)
    );
    assert!(
        !refused.reached_spawn_point && !refused.agent_started,
        "the launch reached its spawn point or started the agent; {}",
        logged(&log)
    );

    // The control, the grant removed: the same machine's launch reaches its
    // spawn point and starts the agent, so neither the seam nor the stand-in
    // is what kept the launch above from getting there.
    let control = machine.launch(false, None, || None, &mut log, "no grant, no token");
    assert!(
        control.reached_spawn_point && control.agent_started,
        "without a grant the launch starts the agent: {}; {}",
        stderr(&control),
        logged(&log)
    );
    assert!(
        !stderr(&control).contains(TOKEN_MISSING),
        "a launch without a grant needs no token"
    );
}

#[test]
fn a_launch_registers_its_record_with_its_token_before_the_agent_starts() {
    let mut log = FailureLog::new(SUITE, "registers-before-the-agent-starts");
    let machine = Machine::new();
    let server = Server::start();

    // Without a grant: the trusted-local record, registered by the time the
    // launch reaches its spawn point.
    let trusted = server.session_with_token();
    assert_eq!(
        server.seen_by_an_approved_call(&trusted.session_id),
        unregistered()
    );
    let launched = machine.launch(
        false,
        Some(&trusted),
        || Some(server.seen_by_an_approved_call(&trusted.session_id)),
        &mut log,
        "no grant, with a token",
    );
    assert!(
        launched.agent_started,
        "the launch starts the agent: {}; {}",
        stderr(&launched),
        logged(&log)
    );
    assert_eq!(
        launched.seen_at_spawn_point,
        Some(registered(SessionTrustClassId::TrustedLocal, false)),
        "the record is registered before the agent starts; {}",
        logged(&log)
    );
    assert!(
        !server.token_still_registers(&trusted),
        "the launch spent its token"
    );

    // Under a grant: the third-party record, registered by the time the
    // launch reaches its spawn point. Whether the agent then starts depends
    // on the host's sandbox and on the proxy's later refusal (module
    // documentation), so it is not asserted. This launch is also the control
    // of the refused launches under a grant: getting past this slice, a
    // launch under a grant reaches its spawn point.
    let third_party = server.session_with_token();
    let launched = machine.launch(
        true,
        Some(&third_party),
        || Some(server.seen_by_an_approved_call(&third_party.session_id)),
        &mut log,
        "under a grant, with a token",
    );
    assert!(
        !stderr(&launched).contains(TOKEN_MISSING),
        "the token was handed over: {}",
        stderr(&launched)
    );
    assert_eq!(
        launched.seen_at_spawn_point,
        Some(registered(SessionTrustClassId::ThirdPartyNoStore, true)),
        "under a grant the record is registered before the launch's spawn point: {}; {}",
        stderr(&launched),
        logged(&log)
    );
    assert_eq!(
        server.seen_by_an_approved_call(&third_party.session_id),
        registered(SessionTrustClassId::ThirdPartyNoStore, true),
        "the launch under a grant registers the third-party record: {}; {}",
        stderr(&launched),
        logged(&log)
    );
}

#[test]
fn a_launch_whose_registration_fails_is_refused_under_a_grant_only() {
    let mut log = FailureLog::new(SUITE, "registration-fails");
    let machine = Machine::new();
    let server = Server::start();

    // The server cannot be reached.
    let mut unreachable = server.session_with_token();
    unreachable.server_url = unreachable_server_url();
    let refused = machine.launch(
        true,
        Some(&unreachable),
        || None,
        &mut log,
        "unreachable, grant",
    );
    assert!(!refused.output.status.success(), "{}", logged(&log));
    assert!(
        stderr(&refused).contains(REGISTRATION_FAILED),
        "the refusal names its id: {}; {}",
        stderr(&refused),
        logged(&log)
    );
    assert!(
        !refused.reached_spawn_point && !refused.agent_started,
        "the launch reached its spawn point or started the agent; {}",
        logged(&log)
    );

    // The server refuses: a token it never minted.
    let mut forged = server.session_with_token();
    forged.token = "ahsrt_0000000000000000000000000000000000000000000000000000000000000000".into();
    let refused = machine.launch(true, Some(&forged), || None, &mut log, "refused, grant");
    assert!(!refused.output.status.success(), "{}", logged(&log));
    assert!(
        stderr(&refused).contains(REGISTRATION_FAILED),
        "the refusal names its id: {}; {}",
        stderr(&refused),
        logged(&log)
    );
    assert!(
        !refused.reached_spawn_point && !refused.agent_started,
        "the launch reached its spawn point or started the agent; {}",
        logged(&log)
    );
    assert_eq!(
        server.seen_by_an_approved_call(&forged.session_id),
        unregistered()
    );

    // Without a grant the same failure does not stop the launch.
    let mut unreachable = server.session_with_token();
    unreachable.server_url = unreachable_server_url();
    let launched = machine.launch(
        false,
        Some(&unreachable),
        || None,
        &mut log,
        "unreachable, no grant",
    );
    assert!(
        launched.agent_started,
        "without a grant a failed registration does not stop the launch: {}; {}",
        stderr(&launched),
        logged(&log)
    );
}
