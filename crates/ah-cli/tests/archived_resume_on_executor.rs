// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA7: resuming an archived session on another,
//! enrolled executor (`specs/Fleet-Session-Archive.md` §5, "Executor
//! targeting").
//!
//! `ah session resume <id> --agent claude-code --executor <e>`, run on a
//! client that has no agent at all, asks the hub; the hub places the
//! continuation on executor `e` and asks it over the enrollment control
//! channel (`PullRpcRequest::ResumeAgent`) to download the AHR, install the
//! native session in its own store and run the agent's resume under
//! `ah agent record`; the executor uploads the continuation's recording with
//! its own recording credential.
//!
//! Nothing on the path is faked (the hub and executors are those of
//! `common/oss_hub_harness.rs`):
//!
//! * the hub is a real single-user `ah server start` **process** (REST and
//!   fleet QUIC, BYO executors enabled, file-backed SQLite);
//! * each executor is a real `ah server enrollment-agent` **process**,
//!   enrolled through the real `ah login --bootstrap-token-file` with a token minted by the
//!   operator route, connected over mTLS QUIC;
//! * the source is a synthetic Claude Code session converted by the real
//!   `ah session import` and registered on the hub through FSA4's route;
//! * the client is the real `ah` binary; the executor runs the real `claude`
//!   under the real `ah agent record`.
//!
//! What the tests prove:
//!
//! * `an_enrolled_executor_resumes_an_archived_session`: the continuation is a
//!   session of the hub placed on that executor, whose `continuesFrom` is the
//!   source; the request `claude` built on the executor carries the archived
//!   history before the new turn; the native session was installed in the
//!   executor's own store; the continuation's uploaded recording holds the new
//!   turn as conversation events and not the history again.
//! * `refusals_name_the_executor_and_place_nothing`: an executor id nobody
//!   enrolled, an enrolled executor that is not connected, and a connected
//!   one that does not advertise `sessions.resume` (its operator's manifest
//!   withdraws it, which leaves it where an executor built before
//!   `ResumeAgent` is) are refused naming the executor, and no session is
//!   created; an executor without the
//!   agent on its `PATH` refuses the resume with `resume_agent_unavailable`,
//!   which reaches the client, and the continuation ends `failed`.
//!
//! # Mocks
//!
//! * The model provider is the scenario mock LLM and every proxy variable of
//!   the executor points at a proxy that refuses everything
//!   (`common/archived_session_fixture.rs` says why); nothing else is a
//!   stand-in.
//!
//! The real-binary test skips visibly when `claude` is not on `PATH`;
//! `AH_TEST_REQUIRE_REAL_CLAUDE=1` turns the skip into a failure.

#![cfg(unix)]

#[path = "common/archived_session_fixture.rs"]
mod archived_session_fixture;
#[path = "common/executor_resume_harness.rs"]
mod executor_resume_harness;
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::ffi::OsString;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use archived_session_fixture::{
    BlockingProxy, FIRST_MARKER, LAST_MARKER, MOCK_REPLY, REQUIRE_REAL_CLAUDE_ENV, ScenarioMockLlm,
    TOOL_MARKER, agent_events_of, assert_holds_the_resumed_turn, real_binary_or_skip, strings_in,
    upload_imported, write_claude_fixture,
};
use executor_resume_harness::{
    World, claude_executor_env, enroll_executor, hub_get, placed_executor, recorded_feature,
    session_count, system_path, walkdir_jsonl,
};
use oss_hub_harness::{Hub, TestLog, server_db};
use serde_json::Value;

const SUITE: &str = "archived-resume-on-executor";

/// How long the client's resume may take on a loaded host: placement, the
/// executor's download and install, and one turn of the real agent.
const RESUME_TIMEOUT: Duration = Duration::from_secs(300);

/// The archived resume's steps on a [`World`].
impl World {
    /// Convert the synthetic Claude Code session with the real
    /// `ah session import` and register it on `hub`; returns its session id.
    async fn import_source(&self, hub: &Hub, log: &mut TestLog) -> Result<String> {
        let native = write_claude_fixture(&self.root.join("fixtures/native"), &self.work);
        let ahr = self.root.join("fixtures/imported.ahr");
        let output = self.ah(
            "import",
            &[
                "--json",
                "session",
                "import",
                native.to_str().context("utf-8")?,
                "--agent",
                "claude-code",
                "--output",
                ahr.to_str().context("utf-8")?,
            ],
            log,
        )?;
        ensure!(output.status.success(), "import; {}", log.context());
        let import: Value = serde_json::from_slice(&output.stdout)?;
        Ok(upload_imported(
            &hub.rest_base(),
            &format!("ApiKey {}", hub.api_key),
            &native,
            &ahr,
            &import,
        )
        .await)
    }

    /// The real `ah session resume <source> --agent claude-code --executor
    /// <executor> --non-interactive --message <probe>` against `hub`, from a
    /// client with no agent installed.
    async fn resume_on(
        &self,
        hub: &Hub,
        source: &str,
        executor: &str,
        probe: &str,
        log: &mut TestLog,
    ) -> Result<std::process::Output> {
        let args = [
            "--json",
            "session",
            "resume",
            source,
            "--server",
            &hub.rest_base(),
            "--api-key",
            &hub.api_key,
            "--agent",
            "claude-code",
            "--executor",
            executor,
            "--non-interactive",
            "--message",
            probe,
        ]
        .map(str::to_string)
        .to_vec();
        self.client(args, RESUME_TIMEOUT, &format!("resume on {executor}"), log).await
    }
}

/// FSA7 verification: an archived session, resumed on an enrolled executor
/// that is not the machine running the command.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_enrolled_executor_resumes_an_archived_session() -> Result<()> {
    let test = "an_enrolled_executor_resumes_an_archived_session";
    let Some(claude) = real_binary_or_skip("claude", REQUIRE_REAL_CLAUDE_ENV, test) else {
        return Ok(());
    };
    let mut log = TestLog::create(SUITE, "resume-on-executor")?;
    let world = World::new()?;
    let hub = Hub::new(world.root.join("hub-home"), "fsa7")?;
    let _server = hub.start(&[], &mut log, "hub start").await?;

    let mock = ScenarioMockLlm::start(&world.root, "claude");
    let proxy = BlockingProxy::start();
    let env = claude_executor_env(&claude, &mock, &proxy)?;
    let executor = enroll_executor(&hub, &world, "fsa7-exec", env, &mut log).await?;
    // The executor says it resumes archived sessions (`sessions.resume`), which
    // is what the hub places a continuation by; since FSA7b it resumes native
    // sessions in place too.
    let advertised =
        recorded_feature(&hub.db_path, &executor.executor_id, "sessions.resume").await?;
    ensure!(
        advertised.len() == 1
            && advertised[0].0 == "available"
            && advertised[0].1["sources"] == serde_json::json!(["archived", "native"]),
        "the executor advertises sessions.resume for archived and native sources: {advertised:?}; {}",
        log.context()
    );
    let source = world.import_source(&hub, &mut log).await?;

    let probe = format!("FSA7-REMOTE-{}", uuid::Uuid::new_v4().simple());
    let output = world.resume_on(&hub, &source, &executor.executor_id, &probe, &mut log).await?;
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
            && continuation["continues_from"] == source.as_str()
            && continuation["status"] == "completed"
            && continuation["exit_code"] == 0
            && continuation["uploaded_frames"].as_u64().unwrap_or(0) > 0,
        "the continuation ran on the executor and its recording was uploaded: {result}; {}",
        log.context()
    );

    // The hub: a new session, continuing the source, placed on the executor.
    let session: Value = hub_get(&hub, &format!("/api/v1/sessions/{continuation_id}"))
        .await?
        .json()
        .await?;
    ensure!(
        session["continuesFrom"] == source.as_str(),
        "the hub links the continuation: {session}; {}",
        log.context()
    );
    let placed = placed_executor(&hub.db_path, continuation_id).await?;
    ensure!(placed == executor.executor_id, "placed on {placed}");

    // The executor: the request its `claude` built carries the history
    // before the new turn, so the native session it resumed was the one
    // written from the archived recording, in its own store.
    let bodies = mock.bodies();
    let history = bodies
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
            history
                .iter()
                .any(|message| strings_in(message).iter().any(|text| text.contains(marker))),
            "{marker} is history before the new turn; {}",
            log.context()
        );
    }
    let native_id = continuation["native_session_id"].as_str().context("native id")?;
    let installed = walkdir_jsonl(&executor.claude_config.join("projects"));
    ensure!(
        installed
            .iter()
            .any(|path| path.file_stem().is_some_and(|stem| stem == native_id)),
        "the native session is in the executor's store: {installed:?}; {}",
        log.context()
    );
    // The executor daemon's own `network.egress.public` feature probe
    // (`ah-executor-features`, `probes/network.rs`) runs in the same
    // environment and asks for cloudflare.com; it is not the agent.
    let attempts: Vec<String> = proxy
        .attempts()
        .into_iter()
        .filter(|line| line != "CONNECT cloudflare.com:443 HTTP/1.1")
        .collect();
    ensure!(
        attempts.is_empty(),
        "nothing on the executor reached another host: {attempts:?}; {}",
        log.context()
    );

    // The continuation's recording, on the hub, holds the new turn.
    let recording = hub_get(
        &hub,
        &format!("/api/v1/sessions/{continuation_id}/recording?format=ahr"),
    )
    .await?;
    ensure!(
        recording.status().is_success(),
        "the continuation's recording"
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

/// The refusals: an executor nobody enrolled, an enrolled one that is not
/// connected and a connected one that does not advertise `sessions.resume`
/// are named and nothing is placed; an executor without the agent refuses the
/// resume with its code, which reaches the client.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusals_name_the_executor_and_place_nothing() -> Result<()> {
    let mut log = TestLog::create(SUITE, "refusals")?;
    let world = World::new()?;
    let hub = Hub::new(world.root.join("hub-home"), "fsa7-refusals")?;
    let _server = hub.start(&[], &mut log, "hub start").await?;
    // Neither executor has `claude` on its PATH.
    let no_agent_env = || vec![("PATH", OsString::from(system_path()))];
    let without_agent =
        enroll_executor(&hub, &world, "fsa7-no-agent", no_agent_env(), &mut log).await?;
    let mut offline =
        enroll_executor(&hub, &world, "fsa7-offline", no_agent_env(), &mut log).await?;
    // An executor that does not resume sessions: its operator's manifest
    // force-disables `sessions.resume` (Executor-Enrollment.md §6.8,
    // "Executor-side manifest"), which places it exactly where an executor
    // built before `ResumeAgent` is, one that does not advertise it.
    let manifest = world.root.join("fsa7-no-resume.features.yaml");
    std::fs::write(
        &manifest,
        "overrides:\n  - name: sessions.resume\n    health:\n      unavailable:\n        \
         reason: \"withdrawn by the operator for the FSA7 test\"\n",
    )?;
    let mut no_resume_env = no_agent_env();
    no_resume_env.push(("AH_EXECUTOR_FEATURES_MANIFEST", manifest.into_os_string()));
    let no_resume =
        enroll_executor(&hub, &world, "fsa7-no-resume", no_resume_env, &mut log).await?;
    let withdrawn =
        recorded_feature(&hub.db_path, &no_resume.executor_id, "sessions.resume").await?;
    ensure!(
        withdrawn.len() == 1 && withdrawn[0].0 == "unavailable",
        "the manifest withdrew sessions.resume: {withdrawn:?}; {}",
        log.context()
    );
    let source = world.import_source(&hub, &mut log).await?;

    // Disconnect one executor: its lease ends with its connection.
    offline.daemon.terminate(Duration::from_secs(60), &log)?;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let pool = server_db(&hub.db_path).await?;
        let owner: Option<(Option<String>,)> =
            sqlx::query_as("SELECT owner_node FROM executor_gateways WHERE executor_id = ?")
                .bind(&offline.executor_id)
                .fetch_optional(&pool)
                .await?;
        pool.close().await;
        if owner.and_then(|(owner,)| owner).is_none() {
            break;
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "the stopped executor kept its lease; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    let before = session_count(&hub.db_path).await?;
    for executor in ["fsa7-nobody-enrolled-this", offline.executor_id.as_str()] {
        let output = world.resume_on(&hub, &source, executor, "go on", &mut log).await?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(
            !output.status.success() && stderr.contains(executor),
            "the refusal names executor {executor}: {stderr}; {}",
            log.context()
        );
        ensure!(
            stderr.contains("not connected"),
            "the refusal says why: {stderr}; {}",
            log.context()
        );
    }
    // Connected, but it does not say it resumes sessions: refused up front,
    // naming the executor and the capability, instead of being sent a request
    // it could not decode.
    let output = world
        .resume_on(&hub, &source, &no_resume.executor_id, "go on", &mut log)
        .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success()
            && stderr.contains(&format!("executor '{}'", no_resume.executor_id))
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

    // An executor without the agent: placed, refused there, reported.
    let output = world
        .resume_on(&hub, &source, &without_agent.executor_id, "go on", &mut log)
        .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success()
            && stderr.contains("resume_agent_unavailable")
            && stderr.contains(&without_agent.executor_id),
        "the executor's refusal reaches the client: {stderr}; {}",
        log.context()
    );
    let result: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("the JSON result; {}", log.context()))?;
    ensure!(
        result["continuation"]["status"] == "failed"
            && result["continuation"]["error_code"] == "resume_agent_unavailable",
        "the continuation records the refusal: {result}; {}",
        log.context()
    );
    log.record("result=ok");
    Ok(())
}
