// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One-shot calls through the real `ah` and the real installed Claude Code,
//! against the LLM API proxy's scenario mock.
//!
//! The mock is the only stand-in (specs/One-Shot-LLM-Calls.md § The library):
//! it plays the provider, so the answer, its timing and its content are the
//! scenario's, and the test spends no one's quota. Everything else is the
//! product: `ah`'s launch, Claude Code's own one-shot mode and JSON output,
//! and this crate. The launch points the agent at the mock with `--llm-api`,
//! as a launch pinned to an endpoint does, so these tests do not exercise
//! account selection.
//!
//! Claude Code must be installed; `AH_TEST_REQUIRE_REAL_AGENTS=1` turns its
//! absence into a failure instead of a skip.

#![cfg(unix)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::AgentSoftware;
use ah_llm_oneshot::{
    Answer, AnswerForm, AnswerSchema, Launcher, ModelChoice, OneShot, OneShotRequest, OneShotTable,
    Principal,
};
use launcher_commands_e2e::{
    PrivateDaemonStop, ProxyHandle, private_daemon_env, resolve_scenario_file,
};

/// Whether Claude Code is installed; a skip is announced, or a failure when
/// real agents are required.
fn claude_installed() -> bool {
    if which::which("claude").is_ok() {
        return true;
    }
    assert!(
        std::env::var_os("AH_TEST_REQUIRE_REAL_AGENTS").is_none(),
        "AH_TEST_REQUIRE_REAL_AGENTS is set and `claude` is not installed"
    );
    tracing::warn!("skipping: `claude` is not installed");
    false
}

/// The text of the user instruction file planted in the launch's home.
const USER_INSTRUCTIONS_MARKER: &str =
    "ONESHOT-TEST: the user's own instructions must not reach a one-shot call.";

/// The model Claude Code 2.1.322's `haiku` alias names.
const HAIKU_MODEL: &str = "claude-haiku-5-5";

fn router_schema() -> AnswerSchema {
    AnswerSchema::new(serde_json::json!({
        "type": "object",
        "properties": {
            "kind": {"type": "string", "enum": ["manager", "web_chat"]},
            "reason": {"type": "string"}
        },
        "required": ["kind", "reason"],
        "additionalProperties": false
    }))
    .expect("the router's schema")
}

/// The operator's configuration naming Claude Code's `haiku` alias as its
/// fast model, resolved by the real resolver: the tier resolver takes it
/// over the world data (SAC-M14), and it is the model the mock serves.
fn fast_tier() -> ah_config_types::agent_config::AgentConfigResolution {
    use ah_config_types::agent_config::{NoConsent, resolve_agent_config};
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
    use ah_config_types::sandbox_profiles::ConfigLayerView;
    let document: toml::Value =
        toml::from_str("[agent-config.model-tiers.fast]\nclaude = \"haiku\"\n").expect("toml");
    let layer = ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        origin: None,
        document: serde_json::to_value(document).expect("json"),
    };
    resolve_agent_config(&[layer], SessionPolicy::UNRESTRICTED, &NoConsent)
}

fn request(deadline: Duration) -> OneShotRequest {
    OneShotRequest {
        principal: Principal {
            user: "test-user".into(),
            tenant: "test-tenant".into(),
        },
        purpose: "router.conversation_kind".into(),
        agent: AgentSoftware::Claude,
        model: ModelChoice::default(),
        system:
            "Decide whether the message is for the manager or for web chat. Answer with JSON only."
                .into(),
        input: "Route this message: why does the build fail?".into(),
        answer: AnswerForm::Json(router_schema()),
        deadline,
        context: None,
    }
}

/// A test's world: a private HOME, AH_HOME and daemon, and the mock.
struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    proxy: ProxyHandle,
    _daemon: PrivateDaemonStop,
    ah_home: PathBuf,
}

impl World {
    async fn new(scenario: &str) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let ah_home = root.join(".test-ah-home");
        std::fs::create_dir_all(root.join("home")).expect("home");
        // A user instruction file in the launch's home: a one-shot call must
        // not carry it (specs/One-Shot-LLM-Calls.md § The launch, "nothing of
        // the user's").
        std::fs::create_dir_all(root.join("home/.claude")).expect("home/.claude");
        std::fs::write(
            root.join("home/.claude/CLAUDE.md"),
            USER_INSTRUCTIONS_MARKER,
        )
        .expect("CLAUDE.md");
        std::fs::create_dir_all(&ah_home).expect("ah home");
        // The mock this workspace built (the nextest setup script exports it);
        // `ProxyHandle` takes it from LLM_API_PROXY_BIN. Every test here is
        // `serial(env)`.
        std::env::set_var(
            "LLM_API_PROXY_BIN",
            ah_test_paths::require_workspace_binary("llm-api-proxy"),
        );
        // The mock lists one model, its provider's default, and answers 404 for
        // any other, as a provider would; make it the fast tier's model, the
        // one Claude Code's `haiku` alias names (the operator's model-tiers above).
        for key in ["AH_MODEL_DEFAULT_ANTHROPIC", "AH_MODEL_DEFAULT_CLAUDE"] {
            std::env::set_var(key, HAIKU_MODEL);
        }
        let scenario_file =
            resolve_scenario_file(&format!("crates/ah-llm-oneshot/tests/scenarios/{scenario}"));
        let proxy = ProxyHandle::spawn(&scenario_file, "claude", &root)
            .await
            .expect("llm-api-proxy test-server starts (cargo build -p llm-api-proxy)");
        let daemon = PrivateDaemonStop::new(&ah_home);
        Self {
            _tmp: tmp,
            root,
            proxy,
            _daemon: daemon,
            ah_home,
        }
    }

    fn one_shot(&self) -> OneShot {
        let mut env: Vec<(OsString, Option<OsString>)> =
            private_daemon_env(&self.root, &self.ah_home)
                .into_iter()
                .map(|(name, value)| (OsString::from(name), value.map(PathBuf::into_os_string)))
                .collect();
        env.push(("NO_COLOR".into(), Some("1".into())));
        env.push((
            "_AH_TEST_HOME".into(),
            Some(self.root.join("home").into_os_string()),
        ));
        let launcher = Launcher {
            ah_program: ah_test_paths::require_workspace_binary("ah"),
            launch_args: vec![
                "--no-sandbox".into(),
                // Claude Code's endpoint is the host root, as ANTHROPIC_BASE_URL
                // takes it; it appends `/v1/messages` itself.
                "--llm-api".into(),
                self.proxy.base_url().into(),
            ],
            env,
        };
        let table =
            OneShotTable::load(&ah_lib_loader::AhLib::embedded()).expect("the shipped table");
        OneShot::new(table, fast_tier(), launcher)
    }
}

/// The call directories this process's calls left behind.
fn leftover_call_dirs() -> Vec<PathBuf> {
    std::fs::read_dir(std::env::temp_dir())
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("ah-oneshot-"))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Every process whose working directory is under `dir` (Linux `/proc`).
/// A whole-table scan, on purpose: the test must find an agent wherever `ah`
/// started it.
fn processes_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()))
        .filter_map(|entry| {
            let cwd = std::fs::read_link(entry.path().join("cwd")).ok()?;
            cwd.starts_with(dir).then(|| {
                let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
                format!(
                    "{} {}",
                    entry.file_name().to_string_lossy(),
                    String::from_utf8_lossy(&cmdline).replace('\0', " ")
                )
            })
        })
        .collect()
}

/// A call answers with the schema's JSON, on the tier's model, and leaves no
/// scratch directory behind.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_call_returns_the_validated_answer() {
    if !claude_installed() {
        return;
    }
    let world = World::new("router-answer.yaml").await;
    let before = leftover_call_dirs();
    let answer = world
        .one_shot()
        .call(&request(Duration::from_secs(60)))
        .await
        .expect("the call answers");
    assert_eq!(
        answer.answer,
        Answer::Json(serde_json::json!({"kind": "manager", "reason": "a code question"}))
    );
    assert_eq!(answer.agent, AgentSoftware::Claude);
    assert!(!answer.agent_version.is_empty());
    assert!(
        answer.model.contains("haiku"),
        "the fast tier's model: {}",
        answer.model
    );
    assert_eq!(answer.account, None, "ah does not report the account yet");
    let request = latest_archived_request(world.proxy.agent_requests_dir())
        .expect("the mock archived the call's request");
    assert_carries_nothing_of_the_users(&request);
    let after = leftover_call_dirs();
    assert!(
        after.iter().all(|dir| before.contains(dir)),
        "call directories left: {after:?}"
    );
}

/// At the deadline the call fails with `timeout`, on time, and the launch's
/// processes and its scratch directory are gone shortly after.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_deadline_kills_the_launch() {
    if !claude_installed() {
        return;
    }
    let world = World::new("slow-answer.yaml").await;
    let before = leftover_call_dirs();
    let deadline = Duration::from_secs(8);
    let start = Instant::now();
    let failure = world
        .one_shot()
        .call(&request(deadline))
        .await
        .expect_err("the mock answers too late");
    let took = start.elapsed();
    assert_eq!(failure.code(), "timeout", "{failure}");
    assert!(
        took < deadline + Duration::from_millis(500),
        "returned after {took:?}"
    );
    let new_dirs: Vec<PathBuf> =
        leftover_call_dirs().into_iter().filter(|d| !before.contains(d)).collect();
    let gone_by = Instant::now() + ah_llm_oneshot::launch::STOP_GRACE + Duration::from_secs(5);
    loop {
        // The launch auto-starts this test's private daemon, which outlives
        // every launch by design (it is stopped when the test ends) and keeps
        // the working directory it was started in; it is not the agent.
        let alive: Vec<String> = new_dirs
            .iter()
            .flat_map(|dir| processes_in(dir))
            .filter(|process| !process.contains(" daemon serve "))
            .collect();
        let dirs_left: Vec<&PathBuf> = new_dirs.iter().filter(|dir| dir.exists()).collect();
        if alive.is_empty() && dirs_left.is_empty() {
            break;
        }
        assert!(
            Instant::now() < gone_by,
            "after the deadline, still running: {alive:?}; directories left: {dirs_left:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// An answer that is not the schema's JSON is `invalid_answer`, with the raw
/// text kept; or, where the agent itself enforces the schema and gives up,
/// `harness_failed`. Either way no answer is returned.
#[tokio::test]
#[serial_test::serial(env)]
async fn prose_where_json_was_asked_is_not_an_answer() {
    if !claude_installed() {
        return;
    }
    let world = World::new("not-json.yaml").await;
    let failure = world
        .one_shot()
        .call(&request(Duration::from_secs(60)))
        .await
        .expect_err("prose is not the schema's JSON");
    assert!(
        matches!(failure.code(), "invalid_answer" | "harness_failed"),
        "{failure}"
    );
}

/// A warm session answers question after question in one process, and is
/// replaced after its turns: with two turns a session, the third question is
/// the first turn of a new one. The questions after the first skip the
/// launch's set-up.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_warm_session_serves_turns_and_is_replaced() {
    if !claude_installed() {
        return;
    }
    let world = World::new("warm-three.yaml").await;
    let one_shot = world.one_shot().with_warm_sessions(ah_llm_oneshot::WarmSettings {
        idle: Duration::from_secs(300),
        max_turns: 2,
    });
    let mut turns = Vec::new();
    let mut answers = Vec::new();
    let mut latencies = Vec::new();
    for _ in 0..3 {
        let answer = one_shot
            .call(&request(Duration::from_secs(60)))
            .await
            .expect("a warm turn answers");
        turns.push(answer.warm_turn);
        latencies.push(answer.latency);
        answers.push(answer.answer);
    }
    one_shot.shutdown().await;
    assert_eq!(turns, [Some(1), Some(2), Some(1)]);
    let reasons: Vec<String> = answers
        .iter()
        .map(|answer| match answer {
            Answer::Json(value) => value["reason"].as_str().unwrap_or_default().to_string(),
            Answer::Text(text) => text.clone(),
        })
        .collect();
    assert_eq!(reasons, ["first", "second", "third"]);
    assert!(
        latencies[1] < latencies[0],
        "the second turn skips the launch's set-up: {latencies:?}"
    );
}

/// The latest request body the mock archived (`request.json`, rewritten on
/// every request, under the requests directory `ProxyHandle` points it at).
fn latest_archived_request(dir: &Path) -> Option<serde_json::Value> {
    fn find(dir: &Path) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path) {
                    return Some(found);
                }
            } else if path.file_name().is_some_and(|name| name == "request.json") {
                return Some(path);
            }
        }
        None
    }
    let file = find(dir)?;
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

/// A warm session's second question starts a fresh thread (Claude Code's
/// `/clear`): its request carries no earlier turn, so calls stay
/// independent of each other.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_warm_question_sees_no_earlier_turn() {
    if !claude_installed() {
        return;
    }
    let world = World::new("warm-three.yaml").await;
    let one_shot = world.one_shot().with_warm_sessions(ah_llm_oneshot::WarmSettings::default());
    for expected_turn in [1, 2] {
        let answer = one_shot
            .call(&request(Duration::from_secs(60)))
            .await
            .expect("a warm turn answers");
        assert_eq!(answer.warm_turn, Some(expected_turn));
    }
    one_shot.shutdown().await;
    let request = latest_archived_request(world.proxy.agent_requests_dir())
        .expect("the mock archived the second question's request");
    // The second question's request comes after the session's `/clear`,
    // which Claude Code records as a local command, and holds nothing of the
    // first question's answer (its `StructuredOutput` call, reason "first").
    let messages = request["messages"].to_string();
    assert!(
        messages.contains("<command-name>/clear</command-name>"),
        "the archived request is the second question's: {messages}"
    );
    assert!(
        !messages.contains("\"first\""),
        "the second question's request carries the first turn: {messages}"
    );
    assert_carries_nothing_of_the_users(&request);
}

/// A one-shot request holds none of the user's instruction files: neither the
/// planted marker nor any `CLAUDE.md` of the host.
fn assert_carries_nothing_of_the_users(request: &serde_json::Value) {
    let text = request.to_string();
    assert!(
        !text.contains("ONESHOT-TEST"),
        "the request carries the planted CLAUDE.md"
    );
    assert!(
        !text.contains("CLAUDE.md"),
        "the request carries a CLAUDE.md"
    );
}
