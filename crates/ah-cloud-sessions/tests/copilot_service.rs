// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Copilot `CloudService` (milestone CENV-M6;
//! `specs/Cloud-Environments.md` § The Copilot cloud agent route) against
//! a scripted `gh`.
//!
//! # Mocks
//!
//! [`FakeGh`] stands in for the `gh` binary behind the service's
//! `GhRunner`: it keeps a small model of one GitHub repository (files on the
//! default branch, Agents secrets, variables, agent tasks and their pull
//! requests) and answers `gh`'s argument lists the way `gh` does, failing
//! with `gh`'s own error lines (`HTTP 403`, `HTTP 404`) where a knob says
//! so. Real GitHub costs premium requests and needs the Copilot policy on;
//! the same service runs against a mock `gh` binary in
//! `tests/copilot_gh_cli.rs` and end to end in ah-cli's
//! `copilot_launch_follow_land_canary`. Everything else is real: the golden
//! declaration, the renderer, the digest and the binding store on disk.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_cloud_sessions::cloud_service::{
    Account, Answer, Binding, CloudService, Cursor, PendingRequest, SessionRef, TaskResult,
    TaskSpec, UserMessage,
};
use ah_cloud_sessions::copilot::gh::{GhOutput, GhRunner};
use ah_cloud_sessions::copilot::{CopilotService, FIREWALL_VARIABLE, SecretSource, SecretValue};
use ah_cloud_sessions::state::CloudState;
use ah_cloud_sessions::{
    ApplyOutcome, BindingStore, Declaration, RenderedEnvironment, ServiceError, ServiceId, binding,
    render, resolve_access,
};
use base64::Engine as _;

const REPO: &str = "metacraft-labs/reprobuild";
const WORKFLOW: &str = ".github/workflows/copilot-setup-steps.yml";
const SECRET: &str = "s3cr3t-installation-token-value-7c1d";
const SESSION: &str = "e2fa49d2-f164-4a56-ab99-498090b8fcdf";

/// One `gh` call as the fake saw it.
#[derive(Clone, Debug)]
struct Call {
    args: Vec<String>,
    stdin: Option<String>,
}

/// The fake's model of the repository, and its knobs.
#[derive(Default)]
struct World {
    calls: Vec<Call>,
    files: BTreeMap<String, (String, String)>, // path -> (sha, content)
    secrets: BTreeMap<String, String>,
    variables: BTreeMap<String, String>,
    commits: Vec<serde_json::Value>,
    /// The states `agent-task view` answers, one per view (the last repeats).
    task_states: Vec<&'static str>,
    views: usize,
    created: bool,
    comments: Vec<String>,
    /// Knobs.
    agent_disabled: bool,
    secret_write_echoes_and_fails: bool,
    writes_forbidden: bool,
    create_prints: Option<String>,
}

#[derive(Clone, Default)]
struct FakeGh(Arc<Mutex<World>>);

fn ok(stdout: impl Into<String>) -> GhOutput {
    GhOutput {
        code: Some(0),
        stdout: stdout.into(),
        stderr: String::new(),
    }
}

fn fail(stderr: impl Into<String>) -> GhOutput {
    GhOutput {
        code: Some(1),
        stdout: String::new(),
        stderr: stderr.into(),
    }
}

impl FakeGh {
    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }

    fn calls(&self) -> Vec<Call> {
        self.world().calls.clone()
    }

    /// The calls that change GitHub (everything but reads).
    fn writes(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| {
                let a = &c.args;
                let contents_read = a[0] == "api" && a.len() == 2;
                let view = a.get(1).is_some_and(|w| w == "view");
                !contents_read && !view
            })
            .map(|c| c.args[..2].join(" "))
            .collect()
    }

    fn answer(&self, args: &[String], stdin: Option<&str>) -> GhOutput {
        let mut w = self.world();
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        match a.as_slice() {
            ["secret", "set", name, "--app", "agents", "--repo", repo] => {
                assert_eq!(*repo, REPO);
                let value = stdin.expect("a secret value arrives on stdin").to_string();
                if w.secret_write_echoes_and_fails {
                    return fail(format!("failed to set secret: bad value {value}\nHTTP 422"));
                }
                if w.writes_forbidden {
                    return fail("HTTP 403: Resource not accessible by integration");
                }
                w.secrets.insert((*name).to_string(), value);
                ok("")
            }
            ["variable", "set", name, "--repo", _, "--body", value] => {
                w.variables.insert((*name).to_string(), (*value).to_string());
                ok("")
            }
            ["variable", "delete", name, "--repo", _] => {
                if w.variables.remove(*name).is_some() {
                    ok("")
                } else {
                    fail("HTTP 404: Not Found (https://api.github.com/repos/x/variables/y)")
                }
            }
            ["api", endpoint] => {
                let path = endpoint
                    .strip_prefix(&format!("repos/{REPO}/contents/"))
                    .expect("contents endpoint");
                match w.files.get(path) {
                    Some((sha, content)) => {
                        // GitHub wraps the base64 at 60 columns.
                        let b64 = base64::engine::general_purpose::STANDARD.encode(content);
                        let wrapped: Vec<String> = b64
                            .as_bytes()
                            .chunks(60)
                            .map(|c| String::from_utf8(c.to_vec()).unwrap())
                            .collect();
                        ok(serde_json::json!({
                            "sha": sha, "encoding": "base64", "content": wrapped.join("\n"),
                        })
                        .to_string())
                    }
                    None => fail("gh: Not Found (HTTP 404)"),
                }
            }
            ["api", "--method", "PUT", endpoint, "--input", "-"] => {
                if w.writes_forbidden {
                    return fail("gh: Resource not accessible by integration (HTTP 403)");
                }
                let path =
                    endpoint.strip_prefix(&format!("repos/{REPO}/contents/")).unwrap().to_string();
                let body: serde_json::Value =
                    serde_json::from_str(stdin.expect("the body arrives on stdin")).unwrap();
                let current = w.files.get(&path).map(|(sha, _)| sha.clone());
                if body.get("sha").and_then(|s| s.as_str()).map(str::to_string) != current {
                    return fail("gh: sha does not match (HTTP 409)");
                }
                let content = String::from_utf8(
                    base64::engine::general_purpose::STANDARD
                        .decode(body["content"].as_str().unwrap())
                        .unwrap(),
                )
                .unwrap();
                let sha = format!("blob{}", w.commits.len() + 1);
                w.files.insert(path, (sha, content));
                w.commits.push(body);
                ok("{}")
            }
            ["agent-task", "create", "-F", "-", "--repo", repo, rest @ ..] => {
                assert_eq!(*repo, REPO);
                assert!(rest.is_empty() || rest[0] == "--base", "{rest:?}");
                if w.agent_disabled {
                    return fail(
                        "failed to create agent task: HTTP 403: Forbidden \
                         (https://api.githubcopilot.com/agents/swe/v1/jobs/o/r)",
                    );
                }
                w.created = true;
                ok(w.create_prints.clone().unwrap_or_else(|| {
                    format!("https://github.com/{REPO}/pull/7/agent-sessions/{SESSION}\n")
                }))
            }
            ["agent-task", "view", id, "--json", _] => {
                assert_eq!(*id, SESSION);
                let i = w.views.min(w.task_states.len().saturating_sub(1));
                w.views += 1;
                let state = w.task_states.get(i).copied().unwrap_or("queued");
                ok(serde_json::json!({
                    "id": SESSION, "name": "Fix", "state": state, "repository": REPO,
                    "pullRequestNumber": 7,
                    "pullRequestUrl": format!("https://github.com/{REPO}/pull/7"),
                    "pullRequestState": "OPEN",
                    "createdAt": "2026-12-17T10:00:00Z",
                    "updatedAt": format!("2026-12-17T10:0{i}:00Z"),
                })
                .to_string())
            }
            ["pr", "view", url, "--json", _] => ok(serde_json::json!({
                "number": 7, "url": url, "state": "OPEN", "isDraft": true,
                "headRefName": "copilot/fix-the-thing",
                "headRepository": {"id": "R_1", "name": "reprobuild"},
                "headRepositoryOwner": {"id": "O_1", "login": "metacraft-labs"},
            })
            .to_string()),
            ["repo", "view", repo, "--json", "url"] => {
                ok(serde_json::json!({"url": format!("https://github.com/{repo}")}).to_string())
            }
            ["pr", "comment", _, "--body-file", "-"] => {
                w.comments.push(stdin.unwrap().to_string());
                ok("")
            }
            other => panic!("the fake gh has no answer for {other:?}"),
        }
    }
}

#[async_trait::async_trait]
impl GhRunner for FakeGh {
    async fn run(&self, args: &[String], stdin: Option<Vec<u8>>) -> std::io::Result<GhOutput> {
        let stdin = stdin.map(|b| String::from_utf8(b).unwrap());
        self.world().calls.push(Call {
            args: args.to_vec(),
            stdin: stdin.clone(),
        });
        Ok(self.answer(args, stdin.as_deref()))
    }
}

/// Secrets from a map (the operator's credential store in a test).
struct MapSecrets(BTreeMap<String, String>);

impl SecretSource for MapSecrets {
    fn value(&self, name: &str) -> Result<Option<SecretValue>, ServiceError> {
        Ok(self.0.get(name).map(SecretValue::new))
    }

    fn describe(&self, name: &str) -> String {
        format!("the test store's {name}")
    }
}

fn service(gh: &FakeGh, secrets: &[(&str, &str)]) -> CopilotService {
    CopilotService::new(
        Box::new(gh.clone()),
        Box::new(MapSecrets(
            secrets.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect(),
        )),
    )
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture() -> String {
    std::fs::read_to_string(crate_dir().join("tests/fixtures/cloud-environments.toml")).unwrap()
}

fn rendered(text: &str) -> RenderedEnvironment {
    let decl = Declaration::parse(text).unwrap();
    let env = decl.environment("reprobuild").unwrap();
    let access =
        resolve_access(env, decl.family_of(env), ServiceId::Copilot, &crate_dir()).unwrap();
    render(ServiceId::Copilot, env, &access).unwrap()
}

fn acct() -> Account {
    Account("default".into())
}

fn session() -> SessionRef {
    SessionRef {
        service: ServiceId::Copilot,
        account: "default".into(),
        session_id: SESSION.into(),
    }
}

fn binding_of(repo: &str) -> Binding {
    Binding {
        service: ServiceId::Copilot,
        account: "default".into(),
        environment: "reprobuild".into(),
        environment_id: repo.into(),
        digest: String::new(),
        applied_at_ms: 0,
        allow_unfit: false,
    }
}

/// A task in `repos`; `revision`, when given, rides on the repository as
/// `owner/name@<revision>` (how `TaskSpec::repos` carries it).
fn task(prompt: &str, repos: &[&str], revision: Option<&str>) -> TaskSpec {
    let mut repos: Vec<String> = repos.iter().map(|r| (*r).to_string()).collect();
    if let Some(rev) = revision {
        let repo = repos.pop().unwrap_or_else(|| REPO.to_string());
        repos.push(format!("{repo}@{rev}"));
    }
    TaskSpec {
        prompt: prompt.into(),
        repos,
        batch_id: "b1".into(),
        task_key: "k1".into(),
    }
}

/// No call carries the secret anywhere but on its standard input.
fn assert_secret_only_on_stdin(gh: &FakeGh) {
    for call in gh.calls() {
        for arg in &call.args {
            assert!(
                !arg.contains(SECRET),
                "the secret is in an argument: {:?}",
                call.args
            );
        }
        if call.args[..2] != ["secret", "set"] {
            assert!(
                !call.stdin.as_deref().unwrap_or("").contains(SECRET),
                "the secret reached another call: {:?}",
                call.args
            );
        }
    }
}

#[tokio::test]
async fn apply_writes_the_secret_the_firewall_and_the_workflow_in_that_order() {
    let gh = FakeGh::default();
    let svc = service(&gh, &[("ARTIFACT_READER", SECRET)]);
    let r = rendered(&fixture());
    let b = svc.apply_environment(&acct(), &r, None).await.unwrap();

    assert_eq!(b.environment_id, REPO);
    assert_eq!(b.digest, r.digest());
    assert_eq!(
        gh.writes(),
        ["secret set", "variable set", "api --method"],
        "the secret exists before the workflow that reads it is committed"
    );
    let w = gh.world();
    assert_eq!(
        w.secrets.get("ARTIFACT_READER").map(String::as_str),
        Some(SECRET)
    );
    assert_eq!(
        w.variables.get(FIREWALL_VARIABLE).map(String::as_str),
        Some("devshells.example.com")
    );
    let committed = &w.files[WORKFLOW].1;
    assert_eq!(committed, &r.artifacts[WORKFLOW].content);
    assert!(
        committed.contains("secrets.ARTIFACT_READER"),
        "the workflow names the secret"
    );
    assert!(
        !committed.contains(SECRET),
        "the workflow never holds its value"
    );
    let message = w.commits[0]["message"].as_str().unwrap();
    assert!(message.starts_with("chore(copilot): apply cloud environment reprobuild ("));
    assert!(
        w.commits[0].get("sha").is_none(),
        "a new file is created without a sha"
    );
    drop(w);
    assert_secret_only_on_stdin(&gh);
}

#[tokio::test]
async fn env_apply_through_bindings_is_digest_idempotent_and_updates_with_the_sha() {
    let dir = tempfile::tempdir().unwrap();
    let store = BindingStore::at(dir.path().join("bindings.json"));
    let gh = FakeGh::default();
    let svc = service(&gh, &[("ARTIFACT_READER", SECRET)]);

    let first = rendered(&fixture());
    let applied = binding::apply(&svc, &store, &acct(), &first, false, false, 10).await.unwrap();
    assert!(
        matches!(applied, ApplyOutcome::Applied { .. }),
        "{applied:?}"
    );
    let calls_after_first = gh.calls().len();

    // Unchanged: no gh call at all.
    let again = binding::apply(
        &svc,
        &store,
        &acct(),
        &rendered(&fixture()),
        false,
        false,
        20,
    )
    .await
    .unwrap();
    assert!(matches!(again, ApplyOutcome::Unchanged { .. }), "{again:?}");
    assert_eq!(
        gh.calls().len(),
        calls_after_first,
        "an unchanged digest calls no gh"
    );

    // Changed on-start: the workflow is rewritten with the current blob's sha.
    let changed = rendered(&fixture().replace(
        "\"repro hooks ensure --vcs\"",
        "\"repro hooks ensure --vcs\", \"just warm\"",
    ));
    let third = binding::apply(&svc, &store, &acct(), &changed, false, false, 30).await.unwrap();
    assert!(matches!(third, ApplyOutcome::Applied { .. }), "{third:?}");
    let w = gh.world();
    assert_eq!(w.commits.len(), 2);
    assert_eq!(
        w.commits[1]["sha"], "blob1",
        "an update names the blob it replaces"
    );
    assert!(w.files[WORKFLOW].1.contains("just warm"));
    drop(w);
    let stored = store.get(ServiceId::Copilot, "default", "reprobuild").unwrap().unwrap();
    assert_eq!(stored.digest, changed.digest());
    assert_eq!(stored.environment_id, REPO);
}

#[tokio::test]
async fn a_workflow_already_committed_is_not_committed_again() {
    let gh = FakeGh::default();
    let r = rendered(&fixture());
    gh.world().files.insert(
        WORKFLOW.into(),
        ("blob0".into(), r.artifacts[WORKFLOW].content.clone()),
    );
    service(&gh, &[("ARTIFACT_READER", SECRET)])
        .apply_environment(&acct(), &r, None)
        .await
        .unwrap();
    assert!(gh.world().commits.is_empty());
    assert_eq!(gh.writes(), ["secret set", "variable set"]);
}

#[tokio::test]
async fn a_missing_secret_value_is_refused_before_anything_is_written() {
    let gh = FakeGh::default();
    let err = service(&gh, &[])
        .apply_environment(&acct(), &rendered(&fixture()), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "secret_missing");
    let text = err.to_string();
    assert!(text.contains("ARTIFACT_READER"), "{text}");
    assert!(text.contains("the test store's ARTIFACT_READER"), "{text}");
    assert!(
        gh.calls().is_empty(),
        "nothing reached gh: {:?}",
        gh.calls()
    );
}

#[tokio::test]
async fn a_failed_secret_write_never_repeats_the_value() {
    let gh = FakeGh::default();
    gh.world().secret_write_echoes_and_fails = true;
    let err = service(&gh, &[("ARTIFACT_READER", SECRET)])
        .apply_environment(&acct(), &rendered(&fixture()), None)
        .await
        .unwrap_err();
    let text = format!("{err} {err:?}");
    assert!(!text.contains(SECRET), "{text}");
    assert!(text.contains("[secret]"), "the echo was replaced: {text}");
    assert_eq!(
        gh.writes(),
        ["secret set"],
        "nothing after the failed secret"
    );
}

#[tokio::test]
async fn a_forbidden_write_names_the_scopes_it_needs() {
    let gh = FakeGh::default();
    gh.world().writes_forbidden = true;
    let err = service(&gh, &[("ARTIFACT_READER", SECRET)])
        .apply_environment(&acct(), &rendered(&fixture()), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "forbidden");
    assert!(err.to_string().contains("workflow"), "{err}");
}

#[tokio::test]
async fn no_hosts_deletes_the_firewall_variable_and_an_absent_one_is_fine() {
    let text = fixture().replace(
        "network = { level = \"limited\", hosts = [\"devshells.example.com\"] }",
        "network = { level = \"limited\" }",
    );
    let r = rendered(&text);
    assert!(!r.artifacts.contains_key(&format!("settings/{FIREWALL_VARIABLE}")));
    let gh = FakeGh::default();
    gh.world().variables.insert(FIREWALL_VARIABLE.into(), "old.example.com".into());
    let svc = service(&gh, &[("ARTIFACT_READER", SECRET)]);
    svc.apply_environment(&acct(), &r, None).await.unwrap();
    assert!(gh.world().variables.is_empty());
    // Applied again with the variable already gone: the 404 is not an error.
    gh.world().files.clear();
    svc.apply_environment(&acct(), &r, None).await.unwrap();
}

#[tokio::test]
async fn launch_sends_the_prompt_on_stdin_and_reads_the_session() {
    let gh = FakeGh::default();
    let svc = service(&gh, &[]);
    let prompt = "--not-an-option: fix the build\nsecond line";
    let s = svc
        .launch(
            &acct(),
            &binding_of(REPO),
            &task(prompt, &[], Some("agents")),
        )
        .await
        .unwrap();
    assert_eq!(s.session_id, SESSION);
    assert_eq!(s.service, ServiceId::Copilot);
    let call = gh.calls().pop().unwrap();
    assert_eq!(
        call.args,
        [
            "agent-task",
            "create",
            "-F",
            "-",
            "--repo",
            REPO,
            "--base",
            "agents"
        ]
    );
    assert_eq!(call.stdin.as_deref(), Some(prompt));

    // The repository may also be given as a URL; gh's queued form is read.
    gh.world().create_prints = Some(format!("job {SESSION} queued\n"));
    let s = svc
        .launch(
            &acct(),
            &binding_of("x/y"),
            &task(
                "p",
                &["https://github.com/metacraft-labs/reprobuild.git"],
                None,
            ),
        )
        .await
        .unwrap();
    assert_eq!(s.session_id, SESSION);
    // An SSH URL holds an `@` of its own and is not read as a revision.
    svc.launch(
        &acct(),
        &binding_of("x/y"),
        &task("p", &["git@github.com:metacraft-labs/reprobuild.git"], None),
    )
    .await
    .unwrap();
    let call = gh.calls().pop().unwrap();
    assert_eq!(
        call.args,
        ["agent-task", "create", "-F", "-", "--repo", REPO]
    );
}

#[tokio::test]
async fn launch_refuses_what_it_cannot_run_without_calling_gh() {
    let gh = FakeGh::default();
    let svc = service(&gh, &[]);
    for (spec, code) in [
        (task("p", &["a/b", "c/d"], None), "usage"),
        (task("p", &["https://example.com/a/b"], None), "usage"),
        (task("  ", &[], None), "usage"),
        (task("p", &[], Some("--force")), "usage"),
    ] {
        let err = svc.launch(&acct(), &binding_of(REPO), &spec).await.unwrap_err();
        assert_eq!(err.code(), code, "{spec:?}: {err}");
    }
    assert!(gh.calls().is_empty());

    gh.world().create_prints = Some("something went sideways\n".into());
    let err = svc.launch(&acct(), &binding_of(REPO), &task("p", &[], None)).await.unwrap_err();
    assert_eq!(err.code(), "launch_refused");
}

#[tokio::test]
async fn a_403_on_launch_says_the_coding_agent_policy_is_off_and_where_to_enable_it() {
    let gh = FakeGh::default();
    gh.world().agent_disabled = true;
    let err = service(&gh, &[])
        .launch(&acct(), &binding_of(REPO), &task("p", &[], None))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "copilot_agent_disabled");
    let text = err.to_string();
    assert!(text.contains(REPO), "{text}");
    assert!(text.contains("not enabled"), "{text}");
    assert!(
        text.contains("https://github.com/settings/copilot"),
        "{text}"
    );
    assert!(text.contains("organization"), "{text}");
}

#[tokio::test]
async fn follow_maps_the_task_states_and_an_unchanged_task_yields_nothing() {
    let gh = FakeGh::default();
    gh.world().task_states = vec!["queued", "in_progress", "completed"];
    let svc = service(&gh, &[]);
    let (events, c1) = svc.poll(&session(), Cursor::default()).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, CloudState::Running);
    assert_eq!(events[0].detail, "queued, pull request open");
    assert!(events[0].at_ms.is_some());
    let (events, c2) = svc.poll(&session(), c1.clone()).await.unwrap();
    assert_eq!(events[0].state, CloudState::Running);
    assert_ne!(c1, c2);
    let (events, c3) = svc.poll(&session(), c2).await.unwrap();
    assert_eq!(events[0].state, CloudState::Finished);
    // The last state repeats with the same updatedAt: no new event.
    let (events, c4) = svc.poll(&session(), c3.clone()).await.unwrap();
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(c3, c4);

    let bad = SessionRef {
        session_id: "--json".into(),
        ..session()
    };
    assert_eq!(
        svc.poll(&bad, Cursor::default()).await.unwrap_err().code(),
        "invalid_session_id"
    );
}

#[tokio::test]
async fn the_result_is_the_pull_request_and_land_reads_its_head() {
    let gh = FakeGh::default();
    gh.world().task_states = vec!["completed"];
    let svc = service(&gh, &[]);
    let TaskResult::PullRequest { url } = svc.result(&session()).await.unwrap() else {
        panic!("expected a pull request");
    };
    assert_eq!(url, format!("https://github.com/{REPO}/pull/7"));
    let head = svc.pull_request(&url).await.unwrap();
    assert_eq!(head.branch, "copilot/fix-the-thing");
    assert_eq!(head.repo, REPO);
    assert_eq!(head.repo_url, format!("https://github.com/{REPO}"));
    assert!(head.is_draft);
    assert_eq!(head.number, 7);
}

#[tokio::test]
async fn send_comments_at_copilot_and_answer_is_unsupported() {
    let gh = FakeGh::default();
    let svc = service(&gh, &[]);
    svc.send(&session(), &UserMessage("also update the docs".into())).await.unwrap();
    assert_eq!(gh.world().comments, ["@copilot also update the docs"]);
    let req = PendingRequest {
        request_id: "r".into(),
        tool: None,
        input: None,
    };
    let err = svc.answer(&session(), &req, Answer::Allow).await.unwrap_err();
    assert_eq!(err.code(), "unsupported");
    assert!(svc.capabilities().apply_environment && svc.capabilities().launch);
    assert!(!svc.capabilities().answer);
}
