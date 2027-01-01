// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA7b: resuming an agent-native session in place on
//! the enrolled executor whose store holds it
//! (`specs/Fleet-Session-Archive.md` §5, "Native session in place";
//! `specs/Federated-Session-Search.md` §7.1).
//!
//! `ah session resume --native claude-code:<id> --executor <e>`, run on a
//! client that has no agent at all, asks the hub
//! (`POST /api/v1/native-sessions/resume`); the hub places a continuation on
//! executor `e` and asks it over the enrollment control channel
//! (`PullRpcRequest::ResumeAgent` with `ResumeSource::Native`) to run the
//! agent's own resume of that session, in the session's recorded working
//! directory, under `ah agent record`; the executor uploads the
//! continuation's recording with its own recording credential.
//!
//! Nothing on the path is faked (the hub and executors are those of
//! `common/oss_hub_harness.rs`):
//!
//! * the hub is a real single-user `ah server start` **process** (REST and
//!   fleet QUIC, BYO executors enabled, file-backed SQLite);
//! * each executor is a real `ah server enrollment-agent` **process**,
//!   enrolled through the real `ah login --bootstrap-token-file` with a token minted by the
//!   operator route, connected over mTLS QUIC;
//! * the native session is a synthetic Claude Code transcript placed in the
//!   executor's own store (`$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl`),
//!   as Claude Code itself would have left it;
//! * the client is the real `ah` binary; the executor runs the real `claude`
//!   under the real `ah agent record`; the live owner of the refused session
//!   is the real `claude`, resuming that session and waiting on a model
//!   endpoint that never answers.
//!
//! What the tests prove:
//!
//! * `an_enrolled_executor_resumes_a_native_session_in_place`: the executor
//!   advertises `sessions.resume` with `native`; the continuation is a session
//!   of the hub placed on that executor that continues no session of the hub
//!   and names its native source; the request `claude` built carries the
//!   session's history before the new turn; the transcript grew in place (the
//!   same file, its history unchanged, no other session written); the
//!   continuation's uploaded recording holds the new turn as conversation
//!   events and not the history.
//! * `refusals_name_the_native_session_and_run_nothing`: an executor that
//!   does not resume native sessions (its `sessions.resume` lists `archived`
//!   only, as an executor built before FSA7b does) is refused up front, `409`
//!   naming it and the capability, and no session is created; an id the
//!   executor's store does not hold fails with `resume_source_not_found`,
//!   naming the id; a session a live `claude` process runs is refused with
//!   `resume_source_in_use`, naming that process, and no agent turn is taken
//!   for it.
//! * `an_enrolled_executor_resumes_a_codex_session_in_place`: the same with
//!   the real `codex` and a Codex thread in the executor's `CODEX_HOME` (the
//!   synthetic fixture converted and written by the real `ah session import`
//!   and `ah session resume-ahr --no-launch`): the request `codex` built
//!   carries the thread's history before the new turn, the rollout grew in
//!   place and no other was written, the continuation's recording holds the
//!   new turn and not the history; and while a real `codex` resumes the same
//!   thread (waiting on a model that never answers), the executor refuses it
//!   with `resume_source_in_use`, naming Codex's thread writer lock.
//!
//! The Verification entry names `ah-rest-server --test
//! native_resume_on_executor`; the test lives in `ah-cli` because the hub and
//! executor processes are the `ah` binary, which `ah-cli` builds, and their
//! harness is `ah-cli`'s (the same amendment FSA7 made). The REST route's
//! refusals that need no executor process are unit-tested in
//! `ah-rest-server` (`handlers::session_continuation`).
//!
//! # Mocks
//!
//! * The model provider is the scenario mock LLM and every proxy variable of
//!   the executor points at a proxy that refuses everything
//!   (`common/archived_session_fixture.rs` says why).
//! * The live owner's model endpoint is a loopback listener that accepts and
//!   never answers, so that the real `claude` stays live, owning its session,
//!   for as long as the test needs; no model is called.
//!
//! Nothing else is a stand-in. The tests skip visibly when `claude` (or, for
//! the Codex test, `codex`) is not on `PATH`; `AH_TEST_REQUIRE_REAL_CLAUDE=1`
//! and `AH_TEST_REQUIRE_REAL_CODEX=1` turn the skip into a failure.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "common/archived_session_fixture.rs"]
mod archived_session_fixture;
#[path = "common/executor_resume_harness.rs"]
mod executor_resume_harness;
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ah_rest_api_contract::NATIVE_SESSION_RESUME_UNAVAILABLE;
use anyhow::{Context, Result, ensure};
use archived_session_fixture::{
    BlockingProxy, FIRST_MARKER, LAST_MARKER, MOCK_REPLY, NATIVE_SESSION, REQUIRE_REAL_CLAUDE_ENV,
    REQUIRE_REAL_CODEX_ENV, ScenarioMockLlm, TOOL_MARKER, agent_events_of,
    assert_holds_the_resumed_turn, real_binary_or_skip, strings_in, write_claude_fixture,
};
use executor_resume_harness::{
    Enrolled, World, claude_executor_env, codex_executor_env, enroll_executor, hub_get,
    placed_executor, recorded_feature, session_count, system_path, walkdir_jsonl,
};
use oss_hub_harness::{Hub, TestLog};
use serde_json::Value;

const SUITE: &str = "native-resume-on-executor";

/// How long the client's resume may take on a loaded host: placement and one
/// turn of the real agent on the executor.
const RESUME_TIMEOUT: Duration = Duration::from_secs(300);

/// Place the synthetic Claude Code session in `executor`'s own store, where
/// Claude Code keeps a session recorded in `work`, and make it older than the
/// quiet period, as a session nobody has touched for a while is. Returns the
/// transcript.
fn place_native_session(executor: &Enrolled, work: &Path) -> Result<PathBuf> {
    let project = executor
        .claude_config
        .join("projects")
        .join(ah_agents::claude_code::session_store::claude_project_dir_for_cwd(work));
    let transcript = write_claude_fixture(&project, work);
    age_out(&transcript)?;
    Ok(transcript)
}

/// Set `transcript`'s modification time well before the quiet period of the
/// ownership check (`NATIVE_SESSION_QUIET_PERIOD`).
fn age_out(transcript: &Path) -> Result<()> {
    let file = std::fs::File::options().write(true).open(transcript)?;
    file.set_modified(SystemTime::now() - Duration::from_secs(3600))?;
    Ok(())
}

/// The real `ah session resume --native <native> --executor <executor>
/// --non-interactive --message <probe>` against `hub`, from a client with no
/// agent installed.
async fn resume_native(
    world: &World,
    hub: &Hub,
    native: &str,
    executor: &str,
    probe: &str,
    log: &mut TestLog,
) -> Result<std::process::Output> {
    let args = [
        "--json",
        "session",
        "resume",
        "--native",
        native,
        "--server",
        &hub.rest_base(),
        "--api-key",
        &hub.api_key,
        "--executor",
        executor,
        "--non-interactive",
        "--message",
        probe,
    ]
    .map(str::to_string)
    .to_vec();
    world
        .client(
            args,
            RESUME_TIMEOUT,
            &format!("resume {native} on {executor}"),
            log,
        )
        .await
}

/// The mock LLM's requests that carry `probe`.
fn requests_carrying(mock: &ScenarioMockLlm, probe: &str) -> Vec<Value> {
    mock.bodies()
        .into_iter()
        .filter(|body| strings_in(body).iter().any(|text| text.contains(probe)))
        .collect()
}

/// FSA7b verification: a native session resumed in place on the enrolled
/// executor whose store holds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "the route is not available in this release (Fleet-Session-Archive.md §5)"]
async fn an_enrolled_executor_resumes_a_native_session_in_place() -> Result<()> {
    let test = "an_enrolled_executor_resumes_a_native_session_in_place";
    let Some(claude) = real_binary_or_skip("claude", REQUIRE_REAL_CLAUDE_ENV, test) else {
        return Ok(());
    };
    let mut log = TestLog::create(SUITE, "resume-in-place")?;
    let world = World::new()?;
    let hub = Hub::new(world.root.join("hub-home"), "fsa7b")?;
    let _server = hub.start(&[], &mut log, "hub start").await?;
    let mock = ScenarioMockLlm::start(&world.root, "claude");
    let proxy = BlockingProxy::start();
    let env = claude_executor_env(&claude, &mock, &proxy)?;
    let executor = enroll_executor(&hub, &world, "fsa7b-exec", env, &mut log).await?;
    let advertised =
        recorded_feature(&hub.db_path, &executor.executor_id, "sessions.resume").await?;
    ensure!(
        advertised.len() == 1
            && advertised[0].0 == "available"
            && advertised[0].1["sources"] == serde_json::json!(["archived", "native"]),
        "the executor advertises sessions.resume for native sources: {advertised:?}; {}",
        log.context()
    );
    let transcript = place_native_session(&executor, &world.work)?;
    let history = std::fs::read(&transcript)?;

    let native = format!("claude-code:{NATIVE_SESSION}");
    let probe = format!("FSA7B-IN-PLACE-{}", uuid::Uuid::new_v4().simple());
    let output = resume_native(
        &world,
        &hub,
        &native,
        &executor.executor_id,
        &probe,
        &mut log,
    )
    .await?;
    ensure!(
        output.status.success(),
        "the resume on the executor failed: {}; {}",
        String::from_utf8_lossy(&output.stderr),
        log.context()
    );
    let result: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("the JSON result; {}", log.context()))?;
    let continuation = &result["continuation"];
    let continuation_id = continuation["session_id"].as_str().context("continuation id")?;
    ensure!(
        result["executor"] == executor.executor_id.as_str()
            && result["native_session"] == native.as_str()
            && result.get("source_session_id").is_none()
            && continuation["status"] == "completed"
            && continuation["exit_code"] == 0
            && continuation["native_session_id"] == NATIVE_SESSION
            && continuation["native_source"] == native.as_str()
            && continuation.get("continues_from").is_none()
            && continuation["uploaded_frames"].as_u64().unwrap_or(0) > 0,
        "the continuation ran in place on the executor and its recording was uploaded: \
         {result}; {}",
        log.context()
    );

    // The hub: a new session, placed on the executor, continuing no session
    // of the hub and naming its native source.
    let session: Value = hub_get(&hub, &format!("/api/v1/sessions/{continuation_id}"))
        .await?
        .json()
        .await?;
    ensure!(
        session["continuesFrom"].is_null()
            && session["task"]["labels"]["agentHarbor.continuation.nativeSource"]
                == native.as_str(),
        "the hub's continuation names its native source: {session}; {}",
        log.context()
    );
    let placed = placed_executor(&hub.db_path, continuation_id).await?;
    ensure!(placed == executor.executor_id, "placed on {placed}");

    // The executor: the request its `claude` built carries the session's
    // history before the new turn, so it resumed this very session.
    let requests = requests_carrying(&mock, &probe);
    let earlier = requests
        .iter()
        .filter_map(|body| body["messages"].as_array())
        .find_map(|messages| {
            let at = messages
                .iter()
                .position(|m| strings_in(m).iter().any(|text| text.contains(&probe)))?;
            Some(messages[..at].to_vec())
        })
        .with_context(|| format!("a request carries the probe; {}", log.context()))?;
    for marker in [FIRST_MARKER, TOOL_MARKER, LAST_MARKER] {
        ensure!(
            earlier
                .iter()
                .any(|message| strings_in(message).iter().any(|text| text.contains(marker))),
            "{marker} is history before the new turn; {}",
            log.context()
        );
    }

    // In place: the same transcript grew by the new turn, its history is
    // unchanged, and no other session was written to the store.
    let grown = std::fs::read(&transcript)?;
    ensure!(
        grown.len() > history.len() && grown.starts_with(&history),
        "the transcript grew in place ({} -> {} bytes); {}",
        history.len(),
        grown.len(),
        log.context()
    );
    ensure!(
        String::from_utf8_lossy(&grown[history.len()..]).contains(&probe),
        "the new turn is in the session's own transcript; {}",
        log.context()
    );
    let sessions = walkdir_jsonl(&executor.claude_config.join("projects"));
    ensure!(
        sessions == vec![transcript.clone()],
        "the store holds the one session it held: {sessions:?}; {}",
        log.context()
    );
    let attempts: Vec<String> = proxy
        .attempts()
        .into_iter()
        // The executor daemon's own `network.egress.public` feature probe
        // (`ah-executor-features`, `probes/network.rs`) runs in the same
        // environment and asks for cloudflare.com; it is not the agent.
        .filter(|line| line != "CONNECT cloudflare.com:443 HTTP/1.1")
        .collect();
    ensure!(
        attempts.is_empty(),
        "nothing on the executor reached another host: {attempts:?}; {}",
        log.context()
    );

    // The continuation's recording, on the hub, holds the new turn and none
    // of the history the session already had.
    let recording = hub_get(
        &hub,
        &format!("/api/v1/sessions/{continuation_id}/recording?format=ahr"),
    )
    .await?;
    ensure!(
        recording.status().is_success(),
        "the continuation's recording; {}",
        log.context()
    );
    let events = agent_events_of(&recording.bytes().await?);
    assert_holds_the_resumed_turn(&events, &probe);
    ensure!(
        events
            .iter()
            .any(|(_, payload)| strings_in(payload).iter().any(|text| text.contains(MOCK_REPLY))),
        "the reply is recorded"
    );
    drop(executor.daemon);
    log.record("result=ok");
    Ok(())
}

/// A model endpoint that accepts every connection and never answers, so a
/// real agent waiting on it stays live.
struct SilentEndpoint {
    url: String,
}

impl SilentEndpoint {
    fn start() -> Result<Self> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        std::thread::spawn(move || {
            // Held open, never written to; dropped with the test process.
            let mut held = Vec::new();
            for stream in listener.incoming().map_while(Result::ok) {
                held.push(stream);
            }
        });
        Ok(Self { url })
    }
}

/// A real `claude` resuming the native session against the silent endpoint:
/// the session's live owner.
struct LiveOwner {
    child: std::process::Child,
}

impl LiveOwner {
    /// Start it as the executor would run it (its store, the session's
    /// working directory) and wait until Claude Code's live-session registry
    /// names it as the session's process; returns it and that process id.
    fn start(
        claude: &Path,
        executor: &Enrolled,
        work: &Path,
        endpoint: &SilentEndpoint,
        proxy: &BlockingProxy,
        log: &mut TestLog,
    ) -> Result<(Self, u32)> {
        let home = work.parent().context("root")?.join("live-owner-home");
        std::fs::create_dir_all(&home)?;
        let mut command = std::process::Command::new(claude);
        command
            .args(["-p", "--resume", NATIVE_SESSION, "hold the session"])
            .current_dir(work)
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    claude.parent().context("claude dir")?.display(),
                    system_path()
                ),
            )
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .env("CLAUDE_CONFIG_DIR", &executor.claude_config)
            .env("ANTHROPIC_BASE_URL", &endpoint.url)
            .env("ANTHROPIC_API_KEY", "sk-ant-test-dummy-not-a-real-key")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_TELEMETRY", "1")
            .env("DISABLE_ERROR_REPORTING", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(log.process_log("live-owner"))?)
            .stderr(std::process::Stdio::null());
        for (name, value) in proxy.env() {
            command.env(name, value);
        }
        let owner = Self {
            child: command.spawn().context("start the live owner")?,
        };
        let registry = executor.claude_config.join("sessions");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let registered = std::fs::read_dir(&registry)
                .into_iter()
                .flatten()
                .map_while(Result::ok)
                .filter_map(|entry| std::fs::read(entry.path()).ok())
                .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .find(|entry| entry["sessionId"] == NATIVE_SESSION)
                .and_then(|entry| entry["pid"].as_u64())
                .and_then(|pid| u32::try_from(pid).ok());
            if let Some(pid) = registered {
                log.record(format!("live owner registered as process {pid}"));
                return Ok((owner, pid));
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "the live owner never registered its session in {}; {}",
                registry.display(),
                log.context()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for LiveOwner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The refusals: an executor built before native resume is refused up front
/// and nothing is placed; an unknown id and a session a live process owns are
/// refused by the executor, named, and no agent turn is taken for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "the route is not available in this release (Fleet-Session-Archive.md §5)"]
async fn refusals_name_the_native_session_and_run_nothing() -> Result<()> {
    let test = "refusals_name_the_native_session_and_run_nothing";
    let Some(claude) = real_binary_or_skip("claude", REQUIRE_REAL_CLAUDE_ENV, test) else {
        return Ok(());
    };
    let mut log = TestLog::create(SUITE, "refusals")?;
    let world = World::new()?;
    let hub = Hub::new(world.root.join("hub-home"), "fsa7b-refusals")?;
    let _server = hub.start(&[], &mut log, "hub start").await?;
    let mock = ScenarioMockLlm::start(&world.root, "claude");
    let proxy = BlockingProxy::start();
    let executor = enroll_executor(
        &hub,
        &world,
        "fsa7b-exec",
        claude_executor_env(&claude, &mock, &proxy)?,
        &mut log,
    )
    .await?;
    // An executor that resumes archived sessions only: its operator's
    // manifest narrows `sessions.resume` to `archived` (Executor-Enrollment.md
    // §6.8, "Executor-side manifest"), which is exactly what an executor built
    // before FSA7b advertises.
    let manifest = world.root.join("fsa7b-archived-only.features.yaml");
    std::fs::write(
        &manifest,
        "overrides:\n  - name: sessions.resume\n    attributes:\n      sources: [archived]\n",
    )?;
    let mut archived_only_env = claude_executor_env(&claude, &mock, &proxy)?;
    archived_only_env.push(("AH_EXECUTOR_FEATURES_MANIFEST", manifest.into_os_string()));
    let archived_only = enroll_executor(
        &hub,
        &world,
        "fsa7b-archived-only",
        archived_only_env,
        &mut log,
    )
    .await?;
    let narrowed =
        recorded_feature(&hub.db_path, &archived_only.executor_id, "sessions.resume").await?;
    ensure!(
        narrowed.len() == 1
            && narrowed[0].0 == "available"
            && narrowed[0].1["sources"] == serde_json::json!(["archived"]),
        "the manifest narrowed sessions.resume to archived: {narrowed:?}; {}",
        log.context()
    );
    let transcript = place_native_session(&executor, &world.work)?;
    let native = format!("claude-code:{NATIVE_SESSION}");

    // Not a native-resuming executor: refused before anything is placed.
    let before = session_count(&hub.db_path).await?;
    let output = resume_native(
        &world,
        &hub,
        &native,
        &archived_only.executor_id,
        "go on",
        &mut log,
    )
    .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success()
            && stderr.contains(&format!("executor '{}'", archived_only.executor_id))
            && stderr.contains("sessions.resume")
            && stderr.contains("HTTP 409"),
        "the refusal names the executor and the missing capability: {stderr}; {}",
        log.context()
    );
    ensure!(
        session_count(&hub.db_path).await? == before,
        "a refused resume creates no session; {}",
        log.context()
    );

    // An id the executor's store does not hold: the executor names it.
    let unknown = uuid::Uuid::new_v4().to_string();
    let unknown_probe = format!("FSA7B-UNKNOWN-{}", uuid::Uuid::new_v4().simple());
    let output = resume_native(
        &world,
        &hub,
        &format!("claude-code:{unknown}"),
        &executor.executor_id,
        &unknown_probe,
        &mut log,
    )
    .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success()
            && stderr.contains("resume_source_not_found")
            && stderr.contains(&unknown)
            && stderr.contains(&executor.executor_id),
        "the unknown id is named: {stderr}; {}",
        log.context()
    );
    let result: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("the JSON result; {}", log.context()))?;
    ensure!(
        result["continuation"]["status"] == "failed"
            && result["continuation"]["error_code"] == "resume_source_not_found",
        "the continuation records the refusal: {result}; {}",
        log.context()
    );

    // A session a live process owns: the real `claude` resuming it, waiting
    // on a model that never answers.
    let endpoint = SilentEndpoint::start()?;
    let (owner, owner_pid) =
        LiveOwner::start(&claude, &executor, &world.work, &endpoint, &proxy, &mut log)?;
    // Only the live process may refuse it, not the turn the owner just
    // appended: the transcript is made old again.
    age_out(&transcript)?;
    let in_use_probe = format!("FSA7B-IN-USE-{}", uuid::Uuid::new_v4().simple());
    let output = resume_native(
        &world,
        &hub,
        &native,
        &executor.executor_id,
        &in_use_probe,
        &mut log,
    )
    .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success()
            && stderr.contains("resume_source_in_use")
            && stderr.contains(&format!("process {owner_pid}"))
            && stderr.contains(NATIVE_SESSION),
        "the refusal names the session and its live owner: {stderr}; {}",
        log.context()
    );
    let result: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("the JSON result; {}", log.context()))?;
    ensure!(
        result["continuation"]["status"] == "failed"
            && result["continuation"]["error_code"] == "resume_source_in_use",
        "the continuation records the refusal: {result}; {}",
        log.context()
    );
    drop(owner);
    for probe in [&unknown_probe, &in_use_probe] {
        ensure!(
            requests_carrying(&mock, probe).is_empty(),
            "a refused resume took no agent turn ({probe}); {}",
            log.context()
        );
    }
    drop(executor.daemon);
    drop(archived_only.daemon);
    log.record("result=ok");
    Ok(())
}

/// `ah <args>` with an isolated home under `world`, `PATH` holding only the
/// system directories and `codex`'s, and `CODEX_HOME` at `codex_home`.
fn ah_with_codex_store(
    world: &World,
    label: &str,
    args: &[&str],
    codex: &Path,
    codex_home: &Path,
    log: &mut TestLog,
) -> Result<std::process::Output> {
    let home = world.root.join(format!("{label}-home"));
    std::fs::create_dir_all(&home)?;
    let output = std::process::Command::new(oss_hub_harness::ah_bin())
        .args(args)
        .current_dir(&home)
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                codex.parent().context("codex dir")?.display(),
                system_path()
            ),
        )
        .env("HOME", &home)
        .env("AH_HOME", home.join(".ah"))
        .env("TMPDIR", &home)
        .env("CLAUDE_CONFIG_DIR", home.join("claude-config"))
        .env("CODEX_HOME", codex_home)
        .env("AH_LOG_FILE", log.process_log(label))
        .env("RUST_LOG", "warn")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .with_context(|| format!("run ah {args:?}"))?;
    log.record(format!(
        "ah {args:?}: {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    ensure!(
        output.status.success(),
        "ah {args:?} failed; {}",
        log.context()
    );
    Ok(output)
}

/// Leave a synthetic Codex session recorded in `work` in `codex_home`, as
/// Codex keeps it, and make it older than the quiet period. The rollout is
/// the synthetic Claude Code fixture converted by the real `ah session
/// import` and written by the real `ah session resume-ahr --agent codex
/// --no-launch` (the Codex `AgentSessionWriter`, whose rollouts the real
/// `codex` resumes in FSA7's `session_resume_archived`). Returns the thread
/// id and the rollout.
fn place_codex_session(
    world: &World,
    codex: &Path,
    codex_home: &Path,
    log: &mut TestLog,
) -> Result<(String, PathBuf)> {
    let fixtures = world.root.join("fixtures");
    let native = write_claude_fixture(&fixtures.join("native"), &world.work);
    let ahr = fixtures.join("imported.ahr");
    let native = native.to_str().context("utf-8")?.to_string();
    let ahr = ahr.to_str().context("utf-8")?.to_string();
    ah_with_codex_store(
        world,
        "import",
        &[
            "--json",
            "session",
            "import",
            &native,
            "--agent",
            "claude-code",
            "--output",
            &ahr,
        ],
        codex,
        codex_home,
        log,
    )?;
    let output = ah_with_codex_store(
        world,
        "install-codex",
        &[
            "--json",
            "session",
            "resume-ahr",
            &ahr,
            "--agent",
            "codex",
            "--no-launch",
        ],
        codex,
        codex_home,
        log,
    )?;
    let installed: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("the resume-ahr result; {}", log.context()))?;
    let thread = installed["native_session_id"].as_str().context("thread id")?.to_string();
    let rollout = PathBuf::from(installed["path"].as_str().context("rollout path")?);
    ensure!(
        rollout.starts_with(codex_home.join("sessions")),
        "the rollout is in the executor's Codex store: {rollout:?}"
    );
    age_out(&rollout)?;
    Ok((thread, rollout))
}

/// A real `codex` resuming `thread` against the silent endpoint: the
/// thread's live owner.
struct LiveCodexOwner {
    child: std::process::Child,
}

impl LiveCodexOwner {
    /// Start it as the executor would run it (its store, the session's
    /// working directory), with its provider pointed at `endpoint`, and wait
    /// until it holds the thread's writer lock.
    fn start(
        codex: &Path,
        codex_home: &Path,
        thread: &str,
        work: &Path,
        endpoint: &SilentEndpoint,
        proxy: &BlockingProxy,
        log: &mut TestLog,
    ) -> Result<Self> {
        let home = work.parent().context("root")?.join("live-codex-home");
        std::fs::create_dir_all(&home)?;
        let mut command = std::process::Command::new(codex);
        command
            .arg("-c")
            .arg(format!(
                "model_providers.agent_harbor.base_url=\"{}/v1\"",
                endpoint.url
            ))
            .args(["exec", "resume", thread, "hold the thread"])
            .current_dir(work)
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    codex.parent().context("codex dir")?.display(),
                    system_path()
                ),
            )
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .env("CODEX_HOME", codex_home)
            .env("OPENAI_API_KEY", "test-fsa7b-key")
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(log.process_log("live-codex-owner"))?)
            .stderr(std::process::Stdio::null());
        for (name, value) in proxy.env() {
            command.env(name, value);
        }
        let owner = Self {
            child: command.spawn().context("start the live Codex owner")?,
        };
        let lock = codex_home.join("thread-writer-locks").join(format!("{thread}.lock"));
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            // The same read-only, non-blocking probe the executor makes.
            let held = std::fs::File::open(&lock).is_ok_and(|file| match file.try_lock_shared() {
                Ok(()) => {
                    let _ = file.unlock();
                    false
                }
                Err(std::fs::TryLockError::WouldBlock) => true,
                Err(_) => false,
            });
            if held {
                log.record(format!("live Codex owner holds {}", lock.display()));
                return Ok(owner);
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "the live Codex owner never took {}; {}",
                lock.display(),
                log.context()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for LiveCodexOwner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// FSA7b with the real `codex`: a Codex thread in the executor's store is
/// resumed in place under `ah agent record` (its history in the request
/// `codex` built, the rollout grown in place, the new turn and not the
/// history in the continuation's recording), and the same thread is refused
/// while a real `codex` holds its writer lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "the route is not available in this release (Fleet-Session-Archive.md §5)"]
async fn an_enrolled_executor_resumes_a_codex_session_in_place() -> Result<()> {
    let test = "an_enrolled_executor_resumes_a_codex_session_in_place";
    let Some(codex) = real_binary_or_skip("codex", REQUIRE_REAL_CODEX_ENV, test) else {
        return Ok(());
    };
    let mut log = TestLog::create(SUITE, "codex-in-place")?;
    let world = World::new()?;
    let hub = Hub::new(world.root.join("hub-home"), "fsa7b-codex")?;
    let _server = hub.start(&[], &mut log, "hub start").await?;
    let mock = ScenarioMockLlm::start(&world.root, "codex");
    let proxy = BlockingProxy::start();
    let codex_home = world.root.join("fsa7b-codex-exec").join("codex-home");
    let env = codex_executor_env(&codex, &mock, &proxy, &codex_home)?;
    let executor = enroll_executor(&hub, &world, "fsa7b-codex-exec", env, &mut log).await?;
    let (thread, rollout) = place_codex_session(&world, &codex, &codex_home, &mut log)?;
    let history = std::fs::read(&rollout)?;

    let native = format!("codex:{thread}");
    let probe = format!("FSA7B-CODEX-IN-PLACE-{}", uuid::Uuid::new_v4().simple());
    let output = resume_native(
        &world,
        &hub,
        &native,
        &executor.executor_id,
        &probe,
        &mut log,
    )
    .await?;
    ensure!(
        output.status.success(),
        "the Codex resume on the executor failed: {}; {}",
        String::from_utf8_lossy(&output.stderr),
        log.context()
    );
    let result: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("the JSON result; {}", log.context()))?;
    let continuation = &result["continuation"];
    let continuation_id = continuation["session_id"].as_str().context("continuation id")?;
    ensure!(
        result["executor"] == executor.executor_id.as_str()
            && result["native_session"] == native.as_str()
            && result["agent"] == "codex"
            && continuation["status"] == "completed"
            && continuation["exit_code"] == 0
            && continuation["native_session_id"] == thread.as_str()
            && continuation["native_source"] == native.as_str()
            && continuation.get("continues_from").is_none()
            && continuation["uploaded_frames"].as_u64().unwrap_or(0) > 0,
        "the Codex continuation ran in place on the executor: {result}; {}",
        log.context()
    );
    let session: Value = hub_get(&hub, &format!("/api/v1/sessions/{continuation_id}"))
        .await?
        .json()
        .await?;
    ensure!(
        session["continuesFrom"].is_null()
            && session["task"]["labels"]["agentHarbor.continuation.nativeSource"]
                == native.as_str(),
        "the hub's continuation names its native source: {session}; {}",
        log.context()
    );
    ensure!(
        placed_executor(&hub.db_path, continuation_id).await? == executor.executor_id,
        "placed on the executor"
    );

    // The request `codex` built (the Responses API's `input`) carries the
    // thread's history before the new turn: it resumed this very thread.
    let request = requests_carrying(&mock, &probe)
        .into_iter()
        .next()
        .with_context(|| format!("a request carries the probe; {}", log.context()))?;
    let input = request["input"].as_array().context("a Responses API input")?;
    let position = |needle: &str| {
        input
            .iter()
            .position(|item| strings_in(item).iter().any(|text| text.contains(needle)))
    };
    let probe_at = position(&probe).context("the probe in the input")?;
    for marker in [FIRST_MARKER, TOOL_MARKER, LAST_MARKER] {
        let at = position(marker)
            .with_context(|| format!("{marker} in the input; {}", log.context()))?;
        ensure!(at < probe_at, "{marker} is history before the new turn");
    }

    // In place: the same rollout grew, its history unchanged, and no other
    // rollout was written.
    let grown = std::fs::read(&rollout)?;
    ensure!(
        grown.len() > history.len() && grown.starts_with(&history),
        "the rollout grew in place ({} -> {} bytes); {}",
        history.len(),
        grown.len(),
        log.context()
    );
    ensure!(
        String::from_utf8_lossy(&grown[history.len()..]).contains(&probe),
        "the new turn is in the thread's own rollout; {}",
        log.context()
    );
    let rollouts = walkdir_jsonl(&codex_home.join("sessions"));
    ensure!(
        rollouts == vec![rollout.clone()],
        "the store holds the one thread it held: {rollouts:?}; {}",
        log.context()
    );

    let recording = hub_get(
        &hub,
        &format!("/api/v1/sessions/{continuation_id}/recording?format=ahr"),
    )
    .await?;
    ensure!(
        recording.status().is_success(),
        "the continuation's recording; {}",
        log.context()
    );
    let events = agent_events_of(&recording.bytes().await?);
    assert_holds_the_resumed_turn(&events, &probe);

    // The same thread while a real `codex` holds its writer lock.
    let endpoint = SilentEndpoint::start()?;
    let owner = LiveCodexOwner::start(
        &codex,
        &codex_home,
        &thread,
        &world.work,
        &endpoint,
        &proxy,
        &mut log,
    )?;
    // Only the live process may refuse it, not the turn just appended.
    age_out(&rollout)?;
    let in_use_probe = format!("FSA7B-CODEX-IN-USE-{}", uuid::Uuid::new_v4().simple());
    let output = resume_native(
        &world,
        &hub,
        &native,
        &executor.executor_id,
        &in_use_probe,
        &mut log,
    )
    .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success()
            && stderr.contains("resume_source_in_use")
            && stderr.contains("writer lock")
            && stderr.contains(&thread),
        "the refusal names the thread and Codex's writer lock: {stderr}; {}",
        log.context()
    );
    drop(owner);
    ensure!(
        requests_carrying(&mock, &in_use_probe).is_empty(),
        "the refused resume took no agent turn; {}",
        log.context()
    );
    drop(executor.daemon);
    log.record("result=ok");
    Ok(())
}

/// The client refuses `--native` before asking the server, whatever the other
/// flags say: in place, a native session is not resumed in this release, and it
/// says so in the server's words. What the argument parser refuses it still
/// refuses first. No server is needed.
#[test]
fn the_client_refuses_what_an_in_place_resume_cannot_do() -> Result<()> {
    let mut log = TestLog::create(SUITE, "client-refusals")?;
    let world = World::new()?;
    let native = format!("claude-code:{NATIVE_SESSION}");
    let unreachable = "http://127.0.0.1:9";
    let base = |extra: &[&str]| -> Vec<String> {
        let mut args = vec![
            "session",
            "resume",
            "--server",
            unreachable,
            "--api-key",
            "unused",
        ];
        args.extend_from_slice(extra);
        args.into_iter().map(str::to_string).collect()
    };
    for (extra, needle) in [
        (
            vec!["--native", "claude-code", "--executor", "e"],
            NATIVE_SESSION_RESUME_UNAVAILABLE,
        ),
        (
            vec!["--native", "goose:11111111-2222-4333-8444-555555555555"],
            NATIVE_SESSION_RESUME_UNAVAILABLE,
        ),
        (
            vec!["--native", "codex:../../etc/passwd", "--executor", "e"],
            NATIVE_SESSION_RESUME_UNAVAILABLE,
        ),
        (
            vec!["--native", &native, "--non-interactive", "--message", "m"],
            NATIVE_SESSION_RESUME_UNAVAILABLE,
        ),
        (
            vec![
                "--native",
                &native,
                "--executor",
                "local",
                "--non-interactive",
                "--message",
                "m",
            ],
            NATIVE_SESSION_RESUME_UNAVAILABLE,
        ),
        (
            vec!["--native", &native, "--executor", "e", "--message", "m"],
            NATIVE_SESSION_RESUME_UNAVAILABLE,
        ),
        (
            vec![
                "--native",
                &native,
                "--executor",
                "e",
                "--cwd",
                "/tmp",
                "--non-interactive",
                "--message",
                "m",
            ],
            NATIVE_SESSION_RESUME_UNAVAILABLE,
        ),
        (
            vec![
                "--native",
                &native,
                "--executor",
                "e",
                "--no-launch",
                "--non-interactive",
                "--message",
                "m",
            ],
            NATIVE_SESSION_RESUME_UNAVAILABLE,
        ),
        (
            vec!["--native", &native, "--agent", "codex", "--executor", "e"],
            "cannot be used with",
        ),
        (
            vec!["some-session", "--native", &native, "--executor", "e"],
            "cannot be used with",
        ),
    ] {
        let args = base(&extra);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = world.ah("client", &args, &mut log)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && stderr.contains(needle),
            "{extra:?} is refused saying {needle:?}: {stderr}; {}",
            log.context()
        );
        ensure!(
            !stderr.contains("cannot reach the server"),
            "{extra:?} was refused before the server was asked: {stderr}"
        );
    }
    // Without --native or --agent, the agent-only flags still need one.
    let args = base(&["some-session", "--executor", "e"]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = world.ah("client", &args, &mut log)?;
    ensure!(
        !output.status.success(),
        "--executor alone is refused; {}",
        log.context()
    );
    log.record("result=ok");
    Ok(())
}
