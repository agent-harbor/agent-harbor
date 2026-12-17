// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `CodexService` (milestone CENV-M7) against fixtures: the environment-config
//! server of CODEX-M1 (`tests/common`), a real gRPC ThreadService and a
//! fixture Codex CLI (`tests/thread_fixture`, which says why fixtures are
//! used), and real git for the landing.
//!
//! Each test writes its full log (requests, CLI calls, results) to a file of
//! its own under the system temp directory and prints only that file's path
//! and size when it fails.

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
mod thread_fixture;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_cloud_sessions::binding::{self, ApplyOutcome, BindingStore};
use ah_cloud_sessions::cloud_service::{
    Account, Answer, CloudService, Cursor, PendingRequest, SessionRef, TaskResult, TaskSpec,
    UserMessage,
};
use ah_cloud_sessions::declaration::Declaration;
use ah_cloud_sessions::state::CloudState;
use ah_cloud_sessions::{RenderedEnvironment, ServiceId, resolve_access};
use ah_codex_cloud::exec::ExecLauncher;
use ah_codex_cloud::model::Repository;
use ah_codex_cloud::repos::{RepoResolver, ResolveError};
use ah_codex_cloud::threads::{ThreadClient, wire};
use ah_codex_cloud::{
    AccessToken, CodexLogin, CodexService, EnvironmentClient, PublishWait, apply_caveats,
};
use thread_fixture::{
    ACCOUNT as T_ACCOUNT, FakeThread, TOKEN as T_TOKEN, ThreadFixture, active, agent_message,
    codex_calls, fake_codex, file_change, not_loaded, turn,
};

const THREAD: &str = "6b228234-6c14-83ed-94cb-f46c9d472045";

/// A per-test log file; on drop during a panic, its path and size are
/// printed (the test-writing guidelines of AGENTS.md).
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-codex-cloud-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    // The failing test's log path goes to stderr, where the runner shows it.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// `owner/name` resolves to a fixed id per slug; `missing/*` does not.
struct FakeResolver;

#[async_trait::async_trait]
impl RepoResolver for FakeResolver {
    async fn resolve(&self, slug: &str) -> Result<Repository, ResolveError> {
        if slug.starts_with("missing/") {
            return Err(ResolveError {
                slug: slug.into(),
                detail: "HTTP 404".into(),
            });
        }
        let id = 1000 + slug.len() as u64;
        Ok(Repository {
            repository_id: format!("github-{id}"),
            git_ref: "main".into(),
            mount_path: None,
            github_link_id: None,
        })
    }
}

const DECLARATION: &str = r#"
[family.devshell-canary]
create = { shipped = "devshell-bundle", project = "canary", system = "x86_64-linux" }
upload = { shipped = "github-release", repository = "agent-harbor/ah-cloud-artifacts" }
access = { shipped = "github-release", app-id = 1234567, installation-id = 76543210 }

[environment.canary]
bundle = { selector = "canary", family = "devshell-canary" }
repos = ["agent-harbor/ah-cloud-canary"]
network = { level = "limited", hosts = ["devshells.example.com"] }
secrets = ["ARTIFACT_READER"]
on-start = ["repro hooks ensure --vcs"]

[environment.canary.services]
codex = { accounts = ["pro-1"] }
cursor = {}
"#;

fn render_for(declaration: &str, service: ServiceId) -> RenderedEnvironment {
    let declaration = Declaration::parse(declaration).unwrap();
    let env = declaration.environment("canary").unwrap();
    let family = declaration.family_of(env);
    let access = resolve_access(env, family, service, Path::new(".")).unwrap();
    ah_cloud_sessions::render(service, env, &access).unwrap()
}

fn render(declaration: &str) -> RenderedEnvironment {
    render_for(declaration, ServiceId::Codex)
}

struct Harness {
    envs: common::Fixture,
    threads: ThreadFixture,
    dir: tempfile::TempDir,
}

impl Harness {
    async fn start() -> Self {
        Self {
            envs: common::Fixture::start().await,
            threads: ThreadFixture::start().await,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn cli_dir(&self) -> PathBuf {
        self.dir.path().join("cli")
    }

    /// The service with a fixture CLI printing `events`.
    fn service(&self, events: &[&str], linger: u32, exit_code: i32) -> CodexService {
        let program = fake_codex(&self.cli_dir(), events, linger, exit_code);
        self.service_with(program, Duration::from_secs(10))
    }

    fn service_with(&self, program: PathBuf, timeout: Duration) -> CodexService {
        let environments = EnvironmentClient::new(
            self.envs.base.clone(),
            CodexLogin {
                access_token: AccessToken::new(common::TOKEN),
                account_id: common::ACCOUNT.into(),
            },
        )
        .unwrap()
        .with_publish_wait(PublishWait {
            timeout: Duration::from_millis(400),
            interval: Duration::from_millis(20),
        });
        let threads = ThreadClient::new(
            &self.threads.origin,
            CodexLogin {
                access_token: AccessToken::new(T_TOKEN),
                account_id: T_ACCOUNT.into(),
            },
        )
        .unwrap();
        let launcher = ExecLauncher::new(
            program,
            Some(self.dir.path().join("codex-home")),
            self.dir.path().join("logs"),
        )
        .with_timing(timeout, Duration::from_millis(20));
        CodexService::new(
            environments,
            Arc::new(threads),
            launcher,
            Arc::new(FakeResolver),
            self.dir.path().join("patches"),
        )
    }

    fn session(&self) -> SessionRef {
        SessionRef {
            service: ServiceId::Codex,
            account: "pro-1".into(),
            session_id: THREAD.into(),
        }
    }
}

fn task(prompt: &str) -> TaskSpec {
    TaskSpec {
        prompt: prompt.into(),
        repos: vec!["agent-harbor/ah-cloud-canary".into()],
        batch_id: "b".into(),
        task_key: "k".into(),
    }
}

fn started(thread: &str) -> String {
    format!(r#"{{"type":"thread.started","thread_id":"{thread}"}}"#)
}

const TURN_STARTED: &str = r#"{"type":"turn.started"}"#;

// ---------------------------------------------------------------- env apply

#[tokio::test]
async fn env_apply_creates_publishes_then_updates_the_bound_configuration() {
    let mut log = TestLog::new("env_apply_creates");
    let h = Harness::start().await;
    let svc = h.service(&[], 0, 0);
    let store = BindingStore::at(h.dir.path().join("bindings.json"));
    let acct = Account("pro-1".into());
    let rendered = render(DECLARATION);

    let first = binding::apply(&svc, &store, &acct, &rendered, false, false, 1).await.unwrap();
    let ApplyOutcome::Applied { binding: b1 } = &first else {
        panic!("first apply: {first:?}");
    };
    log.line(format!("first: {b1:?}"));
    // Created, then published once more (revision 2, selectable).
    let reqs = h.envs.requests();
    let methods: Vec<String> = reqs.iter().map(|r| format!("{} {}", r.method, r.path)).collect();
    log.line(format!("{methods:#?}"));
    assert!(
        methods.iter().any(|m| m == "POST /v1/environment-configs"),
        "{methods:?}"
    );
    assert!(
        methods.iter().any(|m| m.ends_with("/draft/approve")),
        "{methods:?}"
    );
    let create = reqs
        .iter()
        .find(|r| r.method == "POST" && r.path == "/v1/environment-configs")
        .unwrap();
    let body = create.body.clone().unwrap();
    // The slug was resolved, the install script and the network written.
    assert_eq!(body["repositories"][0]["repository_id"], "github-1028");
    assert_eq!(body["repositories"][0]["ref"], "main");
    assert_eq!(body["network_policy"]["type"], "restricted");
    assert_eq!(
        body["network_policy"]["egress_rules"][0]["host"],
        "devshells.example.com"
    );
    let script = body["install_script"].as_str().unwrap();
    assert!(script.contains("repro hooks ensure --vcs"), "{script}");
    assert_eq!(body["name"], rendered.service_name);
    assert!(!b1.environment_id.is_empty());

    // Unchanged: no call at all.
    let before = h.envs.requests().len();
    let again = binding::apply(&svc, &store, &acct, &rendered, false, false, 2).await.unwrap();
    assert!(matches!(again, ApplyOutcome::Unchanged { .. }), "{again:?}");
    assert_eq!(h.envs.requests().len(), before);

    // A changed host: an update of the same configuration, no create.
    let changed = render(&DECLARATION.replace("devshells.example.com", "cache.example.com"));
    let third = binding::apply(&svc, &store, &acct, &changed, false, false, 3).await.unwrap();
    let ApplyOutcome::Applied { binding: b3 } = &third else {
        panic!("changed apply: {third:?}");
    };
    assert_eq!(b3.environment_id, b1.environment_id);
    let new: Vec<_> = h.envs.requests().into_iter().skip(before).collect();
    log.line(format!("update: {new:#?}"));
    assert!(!new.iter().any(|r| r.method == "POST" && r.path == "/v1/environment-configs"));
    let draft = new.iter().find(|r| r.path.ends_with("/draft") && r.method == "PATCH").unwrap();
    assert_eq!(
        draft.body.as_ref().unwrap()["network_policy"]["egress_rules"][0]["host"],
        "cache.example.com"
    );
}

#[tokio::test]
async fn env_apply_adopts_the_one_configuration_of_its_name_when_the_binding_is_lost() {
    let h = Harness::start().await;
    let svc = h.service(&[], 0, 0);
    let acct = Account("pro-1".into());
    let rendered = render(DECLARATION);
    let first = svc.apply_environment(&acct, &rendered, None).await.unwrap();
    // A second device (no binding) applies: the same configuration, updated.
    let second = svc.apply_environment(&acct, &rendered, None).await.unwrap();
    assert_eq!(first.environment_id, second.environment_id);
    let creates = h
        .envs
        .requests()
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/v1/environment-configs")
        .count();
    assert_eq!(creates, 1, "a lost binding must not create a duplicate");
}

#[tokio::test]
async fn env_apply_recreates_a_configuration_deleted_on_the_service() {
    let h = Harness::start().await;
    let svc = h.service(&[], 0, 0);
    let acct = Account("pro-1".into());
    let rendered = render(DECLARATION);
    let mut stale = svc.apply_environment(&acct, &rendered, None).await.unwrap();
    stale.environment_id = "u99~asenvcfg_gone".into();
    let fresh = svc.apply_environment(&acct, &rendered, Some(&stale)).await.unwrap();
    assert_ne!(fresh.environment_id, stale.environment_id);
}

#[tokio::test]
async fn env_apply_names_an_unresolved_repository_and_records_no_binding() {
    let h = Harness::start().await;
    let svc = h.service(&[], 0, 0);
    let store = BindingStore::at(h.dir.path().join("bindings.json"));
    let rendered = render(&DECLARATION.replace("agent-harbor/ah-cloud-canary", "missing/repo"));
    let err = binding::apply(
        &svc,
        &store,
        &Account("pro-1".into()),
        &rendered,
        false,
        false,
        1,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("missing/repo"), "{err}");
    assert!(store.load().unwrap().is_empty());
    assert!(
        h.envs.requests().is_empty(),
        "nothing is written before every repository resolves"
    );
}

#[tokio::test]
async fn env_apply_says_the_install_script_does_not_run_and_why_the_nix_half_cannot() {
    let rendered = render(DECLARATION);
    let caveats = apply_caveats(&rendered);
    assert_eq!(caveats.len(), 2, "{caveats:?}");
    assert!(caveats[0].contains("runs none for an API-published configuration"));
    assert!(caveats[1].contains("no root or sudo") && caveats[1].contains("/nix/store"));
    assert!(caveats[1].contains("CENV-M0"));
    // Negative control: another service's rendering has no Codex caveat.
    assert!(apply_caveats(&render_for(DECLARATION, ServiceId::Cursor)).is_empty());
}

// ------------------------------------------------------------------- launch

#[tokio::test]
async fn launch_runs_codex_exec_cloud_env_detached_and_answers_the_thread() {
    let mut log = TestLog::new("launch_runs");
    let h = Harness::start().await;
    let svc = h.service(&[&started(THREAD), TURN_STARTED], 5, 0);
    let binding = svc
        .apply_environment(&Account("pro-1".into()), &render(DECLARATION), None)
        .await
        .unwrap();
    let t0 = std::time::Instant::now();
    let session = svc
        .launch(
            &Account("pro-1".into()),
            &binding,
            &task("-v fix the parser"),
        )
        .await
        .unwrap();
    log.line(format!("{session:?} after {:?}", t0.elapsed()));
    assert_eq!(session.session_id, THREAD);
    assert_eq!(session.service, ServiceId::Codex);
    // It returned on admission, not when the CLI ended (it lingers 5 s).
    assert!(t0.elapsed() < Duration::from_secs(4), "{:?}", t0.elapsed());
    let calls = codex_calls(&h.cli_dir());
    log.line(format!("{calls:#?}"));
    let args = &calls[0];
    let pos =
        |a: &str| args.iter().position(|x| x == a).unwrap_or_else(|| panic!("{a} in {args:?}"));
    assert!(pos("exec") < pos("--cloud"));
    assert_eq!(args[pos("--env") + 1], binding.environment_id);
    assert!(args.contains(&"--json".to_owned()));
    // The prompt is after `--`, so `-v` is not a flag.
    assert_eq!(args[pos("--") + 1], "-v fix the parser");
    let home = h.dir.path().join("codex-home");
    assert!(args.contains(&format!("CODEX_HOME={}", home.display())));
    assert!(args.contains(&format!("PWD={}", h.dir.path().join("logs").display())));
}

#[tokio::test]
async fn launch_refuses_an_unbound_environment_without_running_the_cli() {
    let h = Harness::start().await;
    let svc = h.service(&[&started(THREAD), TURN_STARTED], 0, 0);
    let unbound = ah_cloud_sessions::cloud_service::Binding {
        service: ServiceId::Codex,
        account: "pro-1".into(),
        environment: "canary".into(),
        environment_id: String::new(),
        digest: String::new(),
        applied_at_ms: 0,
        allow_unfit: false,
    };
    let err = svc.launch(&Account("pro-1".into()), &unbound, &task("x")).await.unwrap_err();
    assert_eq!(err.code(), "not_applied");
    assert!(codex_calls(&h.cli_dir()).is_empty());
}

async fn launch_error(svc: &CodexService) -> ah_cloud_sessions::ServiceError {
    let acct = Account("pro-1".into());
    let binding = svc.apply_environment(&acct, &render(DECLARATION), None).await.unwrap();
    svc.launch(&acct, &binding, &task("x")).await.unwrap_err()
}

#[tokio::test]
async fn launch_errors_name_the_case_and_the_thread() {
    // A thread was created but the CLI exited before the turn was admitted.
    let h = Harness::start().await;
    let svc = h.service(&[&started(THREAD)], 0, 3);
    let err = launch_error(&svc).await;
    assert_eq!(err.code(), "launch_failed");
    assert!(err.to_string().contains(THREAD), "{err}");

    // Codex refused the turn.
    let h = Harness::start().await;
    let svc = h.service(
        &[
            &started(THREAD),
            r#"{"type":"error","message":"environment is not ready"}"#,
        ],
        0,
        1,
    );
    let err = launch_error(&svc).await;
    assert_eq!(err.code(), "launch_refused");
    assert!(err.to_string().contains("environment is not ready"));

    // The safety filter refused it: its own code.
    let h = Harness::start().await;
    let svc = h.service(
        &[&started(THREAD), r#"{"type":"turn.failed","error":{"message":"This content was flagged for possible cybersecurity risk (cyber_policy)"}}"#],
        0,
        1,
    );
    let err = launch_error(&svc).await;
    assert_eq!(err.code(), "safety_blocked");

    // No admission within the wait: a timeout naming the thread.
    let h = Harness::start().await;
    let program = fake_codex(&h.cli_dir(), &[&started(THREAD)], 30, 0);
    let svc = h.service_with(program, Duration::from_millis(300));
    let err = launch_error(&svc).await;
    assert_eq!(err.code(), "launch_timeout");
    assert!(err.to_string().contains(THREAD));

    // No CLI at all.
    let h = Harness::start().await;
    let svc = h.service_with(h.dir.path().join("no-such-codex"), Duration::from_secs(1));
    let err = launch_error(&svc).await;
    assert_eq!(err.code(), "codex_cli_missing");
}

#[tokio::test]
async fn send_resumes_the_thread_and_answer_is_unsupported() {
    let h = Harness::start().await;
    let svc = h.service(&[&started(THREAD), TURN_STARTED], 0, 0);
    svc.send(&h.session(), &UserMessage("and add a test".into())).await.unwrap();
    let args = &codex_calls(&h.cli_dir())[0];
    let sep = args.iter().position(|a| a == "--").unwrap();
    assert_eq!(args[sep - 1], "resume");
    assert_eq!(&args[sep + 1..sep + 3], [THREAD, "and add a test"]);
    assert!(!args.contains(&"--env".to_owned()));

    let bad = SessionRef {
        session_id: "x; rm".into(),
        ..h.session()
    };
    assert_eq!(
        svc.send(&bad, &UserMessage("m".into())).await.unwrap_err().code(),
        "usage"
    );

    let req = PendingRequest {
        request_id: "r".into(),
        tool: None,
        input: None,
    };
    let err = svc.answer(&h.session(), &req, Answer::Allow).await.unwrap_err();
    assert_eq!(err.code(), "unsupported");
}

// ------------------------------------------------------------------- follow

#[tokio::test]
async fn poll_follows_the_thread_through_the_thread_service() {
    let mut log = TestLog::new("poll_follows");
    let h = Harness::start().await;
    let svc = h.service(&[], 0, 0);
    h.threads.put(
        THREAD,
        FakeThread {
            thread: wire::Thread {
                status: active(&[]),
                ..Default::default()
            },
            turns: vec![turn("u1", 4, None)],
            ..Default::default()
        },
    );
    let (events, cursor) = svc.poll(&h.session(), Cursor::default()).await.unwrap();
    assert_eq!(events[0].state, CloudState::Running);
    // Unchanged: nothing new, same cursor.
    let (events, cursor) = svc.poll(&h.session(), cursor).await.unwrap();
    assert!(events.is_empty());

    h.threads.update(THREAD, |t| t.thread.status = active(&[1]));
    let (events, cursor) = svc.poll(&h.session(), cursor).await.unwrap();
    assert_eq!(events[0].state, CloudState::WaitingApproval);

    // Three turns (two pages), the last failed.
    h.threads.update(THREAD, |t| {
        t.thread.status = not_loaded();
        t.turns = vec![
            turn("u1", 1, None),
            turn("u2", 2, None),
            turn("u3", 3, Some("out of disk")),
        ];
    });
    let (events, cursor) = svc.poll(&h.session(), cursor).await.unwrap();
    assert_eq!(events[0].state, CloudState::Failed);
    assert!(events[0].detail.contains("out of disk"));

    h.threads.update(THREAD, |t| t.turns.push(turn("u4", 1, None)));
    let (events, _) = svc.poll(&h.session(), cursor).await.unwrap();
    assert_eq!(events[0].state, CloudState::Finished);

    let calls = h.threads.calls();
    log.line(format!("{calls:#?}"));
    // Every call carried the login, and the turns' second page was read.
    assert!(
        calls
            .iter()
            .all(|c| c.authorization.as_deref() == Some(&format!("Bearer {T_TOKEN}")[..]))
    );
    assert!(calls.iter().all(|c| c.account.as_deref() == Some(T_ACCOUNT)));
    assert!(
        calls
            .iter()
            .any(|c| c.path.ends_with("/ListTurns") && c.cursor.as_deref() == Some("2"))
    );
}

#[tokio::test]
async fn a_safety_blocked_thread_is_shown_as_such_not_as_missing_or_failed() {
    let h = Harness::start().await;
    let svc = h.service(&[], 0, 0);
    h.threads.put(
        THREAD,
        FakeThread {
            thread: wire::Thread {
                status: not_loaded(),
                ..Default::default()
            },
            refuse: Some((
                tonic::Code::PermissionDenied,
                "This thread was flagged by our safety systems".into(),
            )),
            ..Default::default()
        },
    );
    let (events, _) = svc.poll(&h.session(), Cursor::default()).await.unwrap();
    assert_eq!(events[0].state, CloudState::Unknown);
    assert!(
        events[0].detail.starts_with("safety-blocked:"),
        "{}",
        events[0].detail
    );
    let err = svc.result(&h.session()).await.unwrap_err();
    assert_eq!(err.code(), "safety_blocked");

    // A failed turn whose error is the cyber policy: the same state.
    h.threads.update(THREAD, |t| {
        t.refuse = None;
        t.turns = vec![turn("u1", 3, Some("cyber_policy: request blocked"))];
    });
    let (events, _) = svc.poll(&h.session(), Cursor::default()).await.unwrap();
    assert_eq!(events[0].state, CloudState::Unknown);
    assert!(events[0].detail.starts_with("safety-blocked:"));

    // Negative control: a plain permission refusal is an error, not a block.
    h.threads.update(THREAD, |t| {
        t.refuse = Some((tonic::Code::PermissionDenied, "not your thread".into()));
    });
    let err = svc.poll(&h.session(), Cursor::default()).await.unwrap_err();
    assert_eq!(err.code(), "api_error");
}

#[tokio::test]
async fn follow_errors_are_named_and_never_carry_the_token() {
    let h = Harness::start().await;
    let svc = h.service(&[], 0, 0);
    let err = svc.poll(&h.session(), Cursor::default()).await.unwrap_err();
    assert_eq!(err.code(), "not_found");

    // A wrong login: the fixture's refusal quotes the token it expected.
    let wrong = ThreadClient::new(
        &h.threads.origin,
        CodexLogin {
            access_token: AccessToken::new("tok-wrong"),
            account_id: T_ACCOUNT.into(),
        },
    )
    .unwrap();
    h.threads.put(THREAD, FakeThread::default());
    let e = ah_codex_cloud::threads::ThreadReader::read_thread(&wrong, THREAD)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "login_expired");
    assert!(!e.to_string().contains("tok-wrong"));

    // Nothing listening: a transport error.
    let closed = ThreadClient::new(
        &"http://127.0.0.1:9".parse().unwrap(),
        CodexLogin {
            access_token: AccessToken::new(T_TOKEN),
            account_id: T_ACCOUNT.into(),
        },
    )
    .unwrap();
    let e = ah_codex_cloud::threads::ThreadReader::read_thread(&closed, THREAD)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "transport_error", "{e}");
    assert!(!e.to_string().contains(T_TOKEN));
}

// ------------------------------------------------------------------- result

#[tokio::test]
async fn result_is_none_while_active_or_without_changes() {
    let h = Harness::start().await;
    let svc = h.service(&[], 0, 0);
    h.threads.put(
        THREAD,
        FakeThread {
            thread: wire::Thread {
                status: active(&[]),
                ..Default::default()
            },
            items: vec![file_change(
                "u1",
                "a.txt",
                wire::change_kind::Kind::Add(wire::Empty {}),
                "a\n",
            )],
            ..Default::default()
        },
    );
    assert_eq!(svc.result(&h.session()).await.unwrap(), TaskResult::None);
    h.threads.update(THREAD, |t| {
        t.thread.status = not_loaded();
        t.items = vec![agent_message("u1", "nothing to change")];
    });
    assert_eq!(svc.result(&h.session()).await.unwrap(), TaskResult::None);
}

// ------------------------------------------------------------------- canary

/// Runs git with no global or system configuration (no hooks path, no
/// signing) and a fixed identity.
fn git(dir: &Path, args: &[&str], log: &mut TestLog) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Canary")
        .env("GIT_AUTHOR_EMAIL", "canary@example.invalid")
        .env("GIT_COMMITTER_NAME", "Canary")
        .env("GIT_COMMITTER_EMAIL", "canary@example.invalid")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let out = ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(out).unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    log.line(format!(
        "git {args:?} -> {}\n{text}{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    ));
    assert!(
        out.status.success(),
        "git {args:?} failed; see the test log"
    );
    text
}

/// CENV-M7's verification (mock-backed): an environment applied, a task
/// launched through `codex exec --cloud --env`, followed through the
/// ThreadService to a terminal state, and the thread's changes landed as a
/// patch with `git am --3way` and pushed. The live run needs a host with
/// the Codex login and a canary repository the account's Codex connector
/// reaches (CENV-M0).
#[tokio::test]
async fn codex_launch_follow_land_canary() {
    let mut log = TestLog::new("codex_launch_follow_land_canary");
    let h = Harness::start().await;

    // The canary repository: a bare remote and a clone with one commit.
    let root = h.dir.path();
    let remote = root.join("ah-cloud-canary.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"], &mut log);
    let work = root.join("ah-cloud-canary");
    git(
        root,
        &["clone", remote.to_str().unwrap(), work.to_str().unwrap()],
        &mut log,
    );
    std::fs::write(work.join("parser.c"), "int parse(void) {\n  return 0;\n}\n").unwrap();
    std::fs::write(work.join("OLD.md"), "obsolete\n").unwrap();
    git(&work, &["add", "."], &mut log);
    git(&work, &["commit", "-m", "base"], &mut log);
    git(&work, &["push", "origin", "main"], &mut log);
    let base = git(&work, &["rev-parse", "HEAD"], &mut log).trim().to_owned();

    // 1. Apply the environment.
    let svc = h.service(
        &[
            &started(THREAD),
            TURN_STARTED,
            r#"{"type":"turn.completed","usage":{}}"#,
        ],
        1,
        0,
    );
    let store = BindingStore::at(root.join("bindings.json"));
    let acct = Account("pro-1".into());
    let rendered = render(DECLARATION);
    let ApplyOutcome::Applied { binding } =
        binding::apply(&svc, &store, &acct, &rendered, false, false, 1).await.unwrap()
    else {
        panic!("not applied");
    };

    // 2. Launch: the thread exists on the ThreadService once admitted.
    h.threads.put(
        THREAD,
        FakeThread {
            thread: wire::Thread {
                status: active(&[]),
                preview: Some("Make parse return 1".into()),
                git_info: Some(wire::GitInfo {
                    branch: Some("main".into()),
                    origin_url: Some("https://github.com/agent-harbor/ah-cloud-canary.git".into()),
                    sha: Some(base.clone()),
                }),
                ..Default::default()
            },
            turns: vec![turn("u1", 4, None)],
            ..Default::default()
        },
    );
    let session = svc.launch(&acct, &binding, &task("Make parse return 1")).await.unwrap();
    assert_eq!(session.session_id, THREAD);

    // 3. Follow until a terminal state (the cloud finishes after two reads).
    let mut cursor = Cursor::default();
    let mut states = Vec::new();
    for round in 0..20 {
        if round == 2 {
            h.threads.update(THREAD, |t| {
                t.thread.status = not_loaded();
                t.turns = vec![turn("u1", 1, None)];
                t.items = vec![
                    file_change(
                        "u1",
                        "parser.c",
                        wire::change_kind::Kind::Update(wire::Move { move_path: None }),
                        "@@ -1,3 +1,3 @@\n int parse(void) {\n-  return 0;\n+  return 1;\n }\n",
                    ),
                    file_change(
                        "u1",
                        "tests/parse_test.c",
                        wire::change_kind::Kind::Add(wire::Empty {}),
                        "#include <assert.h>\nint main(void) { return 0; }\n",
                    ),
                    file_change(
                        "u1",
                        "OLD.md",
                        wire::change_kind::Kind::Delete(wire::Empty {}),
                        "obsolete\n",
                    ),
                    agent_message("u1", "Done."),
                ];
            });
        }
        let (events, next) = svc.poll(&session, cursor).await.unwrap();
        cursor = next;
        states.extend(events.iter().map(|e| e.state));
        if states.last() == Some(&CloudState::Finished) {
            break;
        }
    }
    log.line(format!("states: {states:?}"));
    // Vacuity guard: the follower saw the run before the finish.
    assert_eq!(states, vec![CloudState::Running, CloudState::Finished]);

    // 4. The result: a patch bundle named for the repository.
    let TaskResult::Patch { path } = svc.result(&session).await.unwrap() else {
        panic!("no patch");
    };
    log.line(format!(
        "patch: {path}\n{}",
        std::fs::read_to_string(&path).unwrap()
    ));
    assert!(
        path.ends_with(&format!("codex-{THREAD}.ah-cloud-canary.patch")),
        "{path}"
    );

    // 5. Land: `git am --3way` on a work branch at the landing tip, push.
    git(&work, &["checkout", "-b", "ah-cloud-land/codex"], &mut log);
    git(&work, &["am", "--3way", &path], &mut log);
    git(&work, &["push", "origin", "HEAD:refs/heads/main"], &mut log);

    let check = root.join("check");
    git(
        root,
        &["clone", remote.to_str().unwrap(), check.to_str().unwrap()],
        &mut log,
    );
    assert_eq!(
        std::fs::read_to_string(check.join("parser.c")).unwrap(),
        "int parse(void) {\n  return 1;\n}\n"
    );
    assert!(check.join("tests/parse_test.c").exists());
    assert!(!check.join("OLD.md").exists());
    let subject = git(&check, &["log", "-1", "--format=%s"], &mut log);
    assert_eq!(subject.trim(), "Make parse return 1");
    // The launch went through `codex exec --cloud --env <the binding>`.
    let calls = codex_calls(&h.cli_dir());
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains(&binding.environment_id));
}
