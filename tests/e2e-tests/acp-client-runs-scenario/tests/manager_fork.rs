// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager fork mechanisms, option E (`specs/Manager-Agent.md`, How a Manager
//! Session Is Made: Candidates Under Evaluation; M12 in
//! `milestones/2026-10-14-Inbox-Prioritization.milestones.org`): a running
//! **baseline** agent is fed Manager Journal entries as turns that the proxy
//! answers itself with one fixed reply, and each event is a fork of it.
//!
//! The cell drives **real agent binaries** against the scenario LLM mock
//! (`tests/scenarios/agent-fork/agent_fork.yaml`, role `journal_feed`), with
//! the production fork mechanisms in `ah_agents::agent_fork`. Per agent:
//!
//! 1. feed the baseline [`FIRST_FEEDS`] entries, each answered `JOURNAL-ACK`;
//! 2. fork it and ask the first event's question;
//! 3. feed [`LATER_FEEDS`] more entries to the same baseline;
//! 4. fork it again and ask the second event's question.
//!
//! It then checks, from what the agents actually sent:
//!
//! - **prefix**: each fork's first request reproduces the baseline's last fed
//!   request, then the fixed reply, then the question (open question 1 of
//!   option E: are the scripted replies carried byte for byte);
//! - **reach**: the second fork's first request also starts with the request
//!   the first fork inherited, then its fixed reply. That is where the first
//!   fork's request left a provider cache entry (the breakpoint on the
//!   preceding assistant reply), so the second fork can read it, subject to
//!   the provider's lookback, which the cell reports as the number of
//!   conversation items between the two;
//! - **baseline**: the baseline keeps answering feeds after each fork, so
//!   forking does not disturb it.
//!
//! The mock proves only Agent Harbor's mechanism, the prefix the requests
//! carry. It supplies its own cache signal, so nothing here asserts on cache
//! tokens; those are measured through the live proxy.
//!
//! ## Mocks
//!
//! Only the LLM is scripted, as everywhere in this crate. Under option E the
//! proxy scripting the feed replies **is** the mechanism under test, not a
//! stand-in for one.

use std::sync::Arc;
use std::time::Duration;

use acp_client_runs_scenario::agent_fork_harness::{
    Captured, ForkRun, PARENT_KEY, TURN_TIMEOUT, agent_version, last_asking,
};
use acp_client_runs_scenario::agent_types::AgentType as HarnessAgent;
use ah_agents::agent_fork::matrix::{PrefixReport, cache_prefix_parts, compare_fork_prefix};
use ah_agents::agent_fork::{AcpForkHost, AcpHostConfig, CodexAppServerHost, ThreadForkOptions};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tracing::info;

/// Entries fed before the first fork.
const FIRST_FEEDS: usize = 5;
/// Entries fed between the first and the second fork.
const LATER_FEEDS: usize = 3;
/// The fixed reply the proxy scripts for every fed entry.
const FEED_ACK: &str = "JOURNAL-ACK";

/// The `n`th fed entry: shaped like a Manager Journal entry (an Org headline,
/// its properties and a short pointer-rich body), and starting with the
/// marker that routes it to `journal_feed`.
fn journal_entry(n: usize) -> String {
    format!(
        "MANAGER-JOURNAL-ENTRY {n:02}\n\
         * 2026-11-13T10:{n:02}:00Z Campaign checkpoint {n}\n\
         :PROPERTIES:\n:SCOPE: campaign\n:CAMPAIGN: inbox-prioritization\n\
         :REPOS: agent-harbor\n:REFS: agent-harbor@0000{n:02}a specs/Manager-Agent.md\n:END:\n\
         Milestone M{n} moved to in_progress; see the plan file for the outstanding tasks."
    )
}

/// The marker a fed entry's request is found by.
fn entry_marker(n: usize) -> String {
    format!("MANAGER-JOURNAL-ENTRY {n:02}")
}

/// One measured row: an agent, its fork mechanism, and what its forks sent.
#[derive(Debug, Serialize)]
struct Row {
    agent: String,
    version: String,
    mechanism: &'static str,
    /// The first fork against the baseline's last feed before it.
    first: PrefixReport,
    /// The second fork against the baseline's last feed before it.
    second: PrefixReport,
    /// The second fork against the first fork's inherited request.
    reach: PrefixReport,
    /// Conversation items the second fork carries between the first fork's
    /// inherited prefix and its own question.
    items_between: usize,
}

/// How a baseline is driven and forked, per agent.
enum Baseline {
    Acp(Arc<AcpForkHost>, String),
    AppServer(Arc<CodexAppServerHost>, String),
}

impl Baseline {
    async fn feed(&self, n: usize) -> Result<()> {
        let text = journal_entry(n);
        let answer = match self {
            Self::Acp(host, session) => host.prompt(session, &text).await?.text,
            Self::AppServer(host, thread) => host.turn(thread, &text).await?.text,
        };
        ensure!(
            answer == FEED_ACK,
            "feed {n}: the baseline answered {answer:?}"
        );
        Ok(())
    }

    /// Fork the baseline in process and ask `question`; returns the answer.
    async fn fork_and_ask(&self, run: &ForkRun, question: &str) -> Result<String> {
        Ok(match self {
            Self::Acp(host, session) => {
                let fork = host.fork_session(session, &run.work).await?;
                host.prompt(&fork, question).await?.text
            }
            Self::AppServer(host, thread) => {
                let fork = host
                    .fork_thread(
                        thread,
                        ThreadForkOptions {
                            ephemeral: false,
                            prediction_mode: false,
                        },
                    )
                    .await?;
                host.turn(&fork, question).await?.text
            }
        })
    }

    async fn shutdown(self) -> Result<()> {
        // The agent's exit status is not part of what is measured.
        let _exit = match self {
            Self::Acp(host, _) => host.shutdown(Duration::from_secs(10)).await?,
            Self::AppServer(host, _) => host.shutdown(Duration::from_secs(10)).await?,
        };
        Ok(())
    }
}

/// The request whose last item asks `question`, the fork's first.
fn first_fork_request<'a>(captured: &'a [Captured], question: &str) -> Result<&'a Captured> {
    captured
        .iter()
        .find(|request| request.asks(question))
        .with_context(|| format!("no fork request asks {question:?}"))
}

/// Feed, fork, feed, fork, then measure, for one baseline.
async fn measure_baseline(
    run: &ForkRun,
    baseline: &Baseline,
    tag: &str,
) -> Result<(PrefixReport, PrefixReport, PrefixReport, usize)> {
    for n in 1..=FIRST_FEEDS {
        baseline.feed(n).await?;
    }
    let first_q = format!("FORK-QUESTION-{tag}1: decide the first event");
    let answer = baseline.fork_and_ask(run, &first_q).await?;
    ensure!(
        answer == format!("FORK-ANSWER-{tag}1"),
        "first fork: {answer:?}"
    );

    let total = FIRST_FEEDS + LATER_FEEDS;
    for n in FIRST_FEEDS + 1..=total {
        baseline.feed(n).await?;
    }
    let second_q = format!("FORK-QUESTION-{tag}2: decide the second event");
    let answer = baseline.fork_and_ask(run, &second_q).await?;
    ensure!(
        answer == format!("FORK-ANSWER-{tag}2"),
        "second fork: {answer:?}"
    );

    let captured = run.captured()?;
    let before_first = last_asking(&captured, &entry_marker(FIRST_FEEDS))?;
    let before_second = last_asking(&captured, &entry_marker(total))?;
    let first_fork = first_fork_request(&captured, &first_q)?;
    let second_fork = first_fork_request(&captured, &second_q)?;
    let format = before_first.format();
    let first = compare_fork_prefix(
        format,
        &before_first.body,
        FEED_ACK,
        &first_q,
        &first_fork.body,
    );
    let second = compare_fork_prefix(
        format,
        &before_second.body,
        FEED_ACK,
        &second_q,
        &second_fork.body,
    );
    let reach = compare_fork_prefix(
        format,
        &before_first.body,
        FEED_ACK,
        &second_q,
        &second_fork.body,
    );
    let items_between = cache_prefix_parts(format, &second_fork.body)
        .len()
        .saturating_sub(cache_prefix_parts(format, &before_first.body).len());
    Ok((first, second, reach, items_between))
}

/// Run one agent's cell; on failure keep the run directory and name it.
async fn cell(
    label: &str,
    harness: HarnessAgent,
    agent: &str,
    tag: &str,
    rows: &mut Vec<Row>,
) -> Result<()> {
    let run = ForkRun::start(label, harness).await?;
    let result = async {
        let (baseline, version, mechanism) = match agent {
            "codex" => {
                let version = agent_version(&run.codex_cli()?.program).await?;
                let host = Arc::new(CodexAppServerHost::start(run.codex_app_server()?).await?);
                let thread = host.start_thread(&run.work).await?;
                (
                    Baseline::AppServer(host, thread),
                    version,
                    "codex_app_server_thread_fork_after_feed",
                )
            }
            _ => {
                let config: AcpHostConfig = match agent {
                    "goose" => run.goose_acp()?,
                    "claude-code-acp" => run.claude_code_acp()?,
                    "opencode" => run.opencode_acp()?,
                    other => anyhow::bail!("no baseline for {other}"),
                };
                let version = agent_version(&config.program).await?;
                let host = Arc::new(AcpForkHost::start(config).await?);
                let session = host.new_session(&run.work).await?;
                (
                    Baseline::Acp(host, session),
                    version,
                    "acp_session_fork_after_feed",
                )
            }
        };
        let measured = measure_baseline(&run, &baseline, tag).await;
        baseline.shutdown().await?;
        let (first, second, reach, items_between) = measured?;
        rows.push(Row {
            agent: agent.to_string(),
            version,
            mechanism,
            first,
            second,
            reach,
            items_between,
        });
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}

/// Option E against the scenario mock: per agent with an in-process fork, a
/// fed baseline's forks reproduce its crafted prefix and can reach the
/// previous fork's cache entry. Writes the measured rows to
/// `$AH_MANAGER_FORK_MATRIX_OUT` (or the temp directory) before asserting.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_manager_baseline_fork_after_proxy_feeding() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
    let mut rows = Vec::new();
    let mut failures = Vec::new();
    for (label, harness, agent, tag) in [
        ("mgr-goose", HarnessAgent::Goose, "goose", "mg"),
        (
            "mgr-claude-acp",
            HarnessAgent::ClaudeCode,
            "claude-code-acp",
            "mc",
        ),
        ("mgr-opencode", HarnessAgent::OpenCode, "opencode", "mo"),
        ("mgr-codex", HarnessAgent::Codex, "codex", "mx"),
    ] {
        if let Err(error) = cell(label, harness, agent, tag, &mut rows).await {
            failures.push(format!("{agent}: {error:#}"));
        }
    }

    let out_dir = std::env::var_os("AH_MANAGER_FORK_MATRIX_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("ah-manager-fork-matrix"));
    std::fs::create_dir_all(&out_dir)?;
    let path = out_dir.join("manager-fork-after-feed.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&rows)?)?;
    info!(matrix = %path.display(), "option E rows recorded");

    ensure!(
        failures.is_empty(),
        "cells failed: {failures:#?}; rows: {}",
        path.display()
    );
    for row in &rows {
        for (what, report) in [("first", &row.first), ("second", &row.second)] {
            ensure!(
                report.parent_prefix_reproduced
                    && report.carries_parent_response
                    && report.ends_with_question,
                "{} {} / {}: the {what} fork does not reproduce the fed baseline: {report:#?}",
                row.agent,
                row.version,
                row.mechanism
            );
        }
        ensure!(
            row.reach.parent_prefix_reproduced && row.reach.carries_parent_response,
            "{} {}: the second fork does not start with the first fork's inherited prefix: {:#?}",
            row.agent,
            row.version,
            row.reach
        );
    }
    Ok(())
}

/// The Claude Code session header ([`ah_agents::claude`] sends it as
/// `X-Claude-Code-Session-Id`), which the proxy's feed stage reads to tell a
/// baseline's turns from its forks' (`specs/Active-Proxy.md` § Journal-feed
/// turns).
const CLAUDE_SESSION_HEADER: &str = "x-claude-code-session-id";

/// The long-lived ACP agent host (`specs/Manager-Agent.md` § "The long-lived
/// ACP agent host") runs claude-code-acp's baseline and its forks in one
/// process behind one capture wrapper, so the wrapper's feed stage can tell
/// them apart only by what each request says about its session. This pins
/// what claude-code-acp sends: every request of a session's turn names that
/// ACP session in `X-Claude-Code-Session-Id`, a `session/fork` session names
/// its **own** id (not the baseline's), and no two forks share one. A
/// baseline's later feeds still name the baseline.
///
/// Needs `claude-code-acp` on `PATH` (the dev shell's).
///
/// ## Mocks
///
/// Only the LLM: the scenario mock, whose request log keeps each request's
/// headers. claude-code-acp and the Claude Code inside it are the real ones.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_claude_code_acp_fork_sessions_name_their_own_session() -> Result<()> {
    let run = ForkRun::start("mgr-acp-session-id", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let config = run.claude_code_acp()?;
        let version = agent_version(&config.program).await?;
        let host = Arc::new(AcpForkHost::start(config).await?);
        let baseline = host.new_session(&run.work).await?;
        let feed = |n: usize| {
            let host = host.clone();
            let baseline = baseline.clone();
            async move {
                let answer = host.prompt(&baseline, &journal_entry(n)).await?.text;
                ensure!(answer == FEED_ACK, "feed {n}: {answer:?}");
                anyhow::Ok(())
            }
        };
        feed(1).await?;
        feed(2).await?;
        let mut forks = Vec::new();
        for tag in ["ms1", "ms2"] {
            let fork = host.fork_session(&baseline, &run.work).await?;
            let question = format!("FORK-QUESTION-{tag}: which session is this?");
            let answer = host.prompt(&fork, &question).await?.text;
            ensure!(
                answer == format!("FORK-ANSWER-{tag}"),
                "fork {tag}: {answer:?}"
            );
            forks.push((fork, question));
            if tag == "ms1" {
                feed(3).await?;
            }
        }
        let _exit = host.shutdown(Duration::from_secs(10)).await?;

        let captured = run.captured()?;
        let session_of = |marker: &str| -> Result<String> {
            let request = captured
                .iter()
                .find(|request| request.asks(marker))
                .with_context(|| format!("no request asks {marker:?}"))?;
            ensure!(
                request.header("x-claude-code-agent-id").is_none(),
                "{marker}: a top-level turn carries no sub-agent header"
            );
            request.header(CLAUDE_SESSION_HEADER).map(str::to_string).with_context(|| {
                format!("claude-code-acp {version}: {marker} sends no {CLAUDE_SESSION_HEADER}")
            })
        };
        for n in 1..=3 {
            let session = session_of(&entry_marker(n))?;
            ensure!(
                session == baseline,
                "claude-code-acp {version}: feed {n} names {session}, not the baseline {baseline}"
            );
        }
        for (fork, question) in &forks {
            let session = session_of(question)?;
            ensure!(
                session == *fork && session != baseline,
                "claude-code-acp {version}: the fork {fork} names {session} (baseline {baseline})"
            );
        }
        ensure!(forks[0].0 != forks[1].0, "two forks, two sessions");
        info!(%version, %baseline, forks = ?forks.iter().map(|(f, _)| f).collect::<Vec<_>>(),
              "claude-code-acp sessions name themselves");
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}

/// `FM-AREQ37`, claude-code-acp's decided Manager mechanism, through the
/// production feed stage in its long-lived-host form
/// (`specs/Active-Proxy.md` § "Journal-feed turns", long-lived host): one
/// claude-code-acp process under one capture wrapper
/// (`llm-api-proxy raw-tls-mitm-launch --manager-feed '{"role":"host",…}'`),
/// its sessions registered with `register_host_session` as the host makes
/// them. It checks, from what reached the scenario mock and the wrapper's
/// ledger and record:
///
/// - **answered**: the registered baseline's feeds are answered with the
///   fixed reply, recorded under the baseline's ACP session id, and none
///   reaches the mock;
/// - **prefix**: the registered fork's question reaches the mock carrying
///   every fed entry, each followed by the fixed reply, then the question;
/// - **record**: the fork's first turn advanced its baseline's cache record.
///
/// Needs `claude-code-acp` and `claude` on `PATH` and a current
/// `llm-api-proxy` (`just test-rust-package` builds it).
///
/// ## Mocks
///
/// Only the LLM: the scenario mock stands in for Anthropic behind the
/// capture wrapper. claude-code-acp, the wrapper and the stage are real.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_claude_code_acp_host_feeds_its_baseline_and_forwards_its_fork() -> Result<()> {
    use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
    use ah_domain_types::manager_feed::{
        FEED_REPLY_TEXT, HostSession, ManagerFeedSpec, register_host_session,
    };
    const FED: usize = 3;
    let run = ForkRun::start("mgr-acp-host", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let acp = run.claude_code_acp()?;
        let mitm = run.dir().join("mitm");
        let state = run.dir().join("feed-state");
        std::fs::create_dir_all(&mitm)?;
        // No warm call: the record's cached count must come from the fork's
        // first turn alone.
        let spec =
            serde_json::json!({"role": "host", "state_dir": state, "never_warm": true}).to_string();
        // claude-code-acp's endpoint is the wrapper, which forwards to the
        // mock; it trusts the wrapper's CA through NODE_EXTRA_CA_CERTS.
        let mut env: Vec<(String, String)> =
            acp.env.iter().filter(|(key, _)| key != "ANTHROPIC_BASE_URL").cloned().collect();
        env.push((
            "NODE_EXTRA_CA_CERTS".into(),
            mitm.join("ca.pem").display().to_string(),
        ));
        let config = AcpHostConfig {
            program: resolve_or_build_binary("llm-api-proxy")?,
            args: vec![
                "raw-tls-mitm-launch".into(),
                "--out-dir".into(),
                mitm.display().to_string(),
                "--origin".into(),
                "192.0.2.1:443".into(),
                "--inherit-child-stdio".into(),
                "--agent".into(),
                "claude".into(),
                "--route".into(),
                format!("127.0.0.1={}", run.base_url()),
                "--child-env-template".into(),
                "ANTHROPIC_BASE_URL={mitm_url}".into(),
                "--manager-feed".into(),
                spec.clone(),
                "--".into(),
                acp.program.display().to_string(),
            ],
            env,
            ..acp
        };
        let host = Arc::new(AcpForkHost::start(config).await?);
        let baseline = host.new_session(&run.work).await?;
        register_host_session(
            &state,
            &HostSession::Baseline {
                conversation: baseline.clone(),
            },
        )?;
        for n in 1..=FED {
            let answer = host.prompt(&baseline, &journal_entry(n)).await?.text;
            ensure!(answer == FEED_REPLY_TEXT, "feed {n}: {answer:?}");
        }
        let fork = host.fork_session(&baseline, &run.work).await?;
        register_host_session(
            &state,
            &HostSession::Fork {
                conversation: fork.clone(),
                baseline: baseline.clone(),
            },
        )?;
        let question = "FORK-QUESTION-ms1: which session is this?".to_string();
        let answer = host.prompt(&fork, &question).await?.text;
        ensure!(answer == "FORK-ANSWER-ms1", "fork: {answer:?}");
        let _exit = host.shutdown(Duration::from_secs(10)).await?;

        let captured = run.captured()?;
        for n in 1..=FED {
            ensure!(
                !captured.iter().any(|request| request.asks(&entry_marker(n))),
                "feed {n} reached the mock"
            );
        }
        let fork_first = first_fork_request(&captured, &question)?;
        ensure!(
            fork_first.header(CLAUDE_SESSION_HEADER) == Some(fork.as_str()),
            "the fork's question names the fork"
        );
        let carried = fed_conversation(&fork_first.body);
        let expected = expected_fork_conversation(FED, &question);
        ensure!(
            carried == expected,
            "the fork carries the fed prefix:\n{carried:#?}\nexpected:\n{expected:#?}"
        );
        let ledger: Vec<serde_json::Value> = std::fs::read_to_string(
            mitm.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE),
        )?
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["kind"] == "manager_feed_turn")
        .collect();
        ensure!(
            ledger.len() >= FED
                && ledger.iter().all(|record| {
                    record["conversation"] == baseline && record.get("warm_call").is_none()
                }),
            "every answered turn is the baseline's, none warmed: {ledger:#?}"
        );
        // The stage's record, read through a stage of the same spec.
        let reader = llm_api_proxy::manager_feed::FeedStage::new(
            ManagerFeedSpec::from_json(&spec).map_err(anyhow::Error::msg)?,
            Some(Arc::new(
                llm_api_proxy::monitor_bootstrap::SynthesizedTurnLedger::open(
                    &run.dir().join("reader-ledger.jsonl"),
                )?,
            )),
        )?;
        let record = reader.read_record_of(&baseline);
        ensure!(
            record.cached_blocks > 0 && record.cached_blocks <= record.fed_blocks,
            "the fork's first turn advanced its baseline's record: {record:?}"
        );
        info!(%baseline, %fork, ?record, "claude-code-acp host through the feed stage");
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}

/// The agy version the agy row below was measured on.
const AGY_VERSION: &str = "1.5.5";

/// Option D, and the agy row of the fork matrix: an `agy acp` parent of two
/// turns is forked through its in-process language server
/// (`ForkConversation`), the fork is opened with ACP `session/load` and asked
/// a question.
///
/// Recorded result (2026-11-13, agy 1.5.5): the fork's first request
/// **diverges in its system prompt**, which ends with the conversation's
/// own `Conversation ID:` (and its artifact directory), while its tools and
/// the parent's history are carried unchanged. A Gemini prefix starts with
/// the system instruction, so a forked agy conversation reads no cache past
/// that point. The test asserts exactly that and fails when it changes.
///
/// Needs agy 1.5.5 or later (`AH_TEST_AGY`, or `agy` on `PATH`).
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agy_fork_conversation_prefix() -> Result<()> {
    use ah_agents::agent_fork::agy::AgyLanguageServer;
    let run = ForkRun::start("mgr-agy", HarnessAgent::AntiGravity).await?;
    let result = async {
        let host = Arc::new(AcpForkHost::start(run.agy_acp()?).await?);
        let version = host.agent_version().context("agy reports its version")?.to_string();
        ensure!(
            version == AGY_VERSION,
            "agy is now {version}, but its row was measured on {AGY_VERSION}. Re-measure it, \
             record it in specs/3rd-Party-Agents/Prompt-Caching.md, then update AGY_VERSION"
        );
        let parent = host.new_session(&run.work).await?;
        for n in 1..=2 {
            let answer = host.prompt(&parent, &format!("PARENT-TURN-{n}")).await?.text;
            ensure!(
                answer == format!("PARENT-ANSWER-{n}"),
                "parent turn {n}: {answer:?}"
            );
        }
        let server = AgyLanguageServer::from_log(&run.agy_log(), Duration::from_secs(30)).await?;
        let fork = server.fork_conversation(&parent, &run.work).await?;
        host.load_session(&fork, &run.work).await?;
        let question = "FORK-QUESTION-y1: what do you hold?";
        let answer = host.prompt(&fork, question).await?.text;
        ensure!(answer == "FORK-ANSWER-y1", "fork: {answer:?}");
        let _exit = host.shutdown(Duration::from_secs(10)).await?;

        let captured = run.captured()?;
        let parent_last = last_asking(&captured, "PARENT-TURN-2")?;
        let fork_first = first_fork_request(&captured, question)?;
        let format = parent_last.format();
        let report = compare_fork_prefix(
            format,
            &parent_last.body,
            "PARENT-ANSWER-2",
            question,
            &fork_first.body,
        );
        info!(?report, "agy ForkConversation prefix");
        // The proxy may log agy's request in its native Gemini shape (the
        // system instruction is `systemInstruction`) or translated to chat
        // (the system prompt is `messages[0]`, role `system`); either way the
        // divergence must be the conversation's own ID in the system prompt.
        let divergence = report.divergence.as_ref().context("the fork diverges")?;
        ensure!(
            divergence.parent_excerpt.contains("Conversation ID:")
                && divergence.fork_excerpt.contains("Conversation ID:"),
            "agy {version}: the matrix records a divergence at the system prompt's \
             Conversation ID: {report:#?}"
        );
        let parent_parts = cache_prefix_parts(format, &parent_last.body);
        let fork_parts = cache_prefix_parts(format, &fork_first.body);
        let differing: Vec<&str> = parent_parts
            .iter()
            .zip(&fork_parts)
            .filter(|(p, f)| p != f)
            .map(|(p, _)| p.label.as_str())
            .collect();
        ensure!(
            differing == [divergence.part.as_str()] && fork_parts.len() > parent_parts.len(),
            "agy {version}: only the system prompt differs; the tools and the parent's history \
             are carried unchanged (differing parts: {differing:?})"
        );
        ensure!(
            report.carries_parent_response && report.ends_with_question,
            "agy {version}: the fork carries the parent's answer and then the question"
        );
        let system = &fork_parts
            .iter()
            .find(|part| part.label == divergence.part)
            .context("the divergent part")?
            .bytes;
        ensure!(
            system.contains(&format!("Conversation ID: {fork}")),
            "agy {version}: the fork's system prompt names its own conversation"
        );

        // Technique G (specs/Manager-Agent.md § G. Proxy prefix normalization):
        // the TEST-ONLY normalizer of the proxy, applied to the requests agy
        // really sent, as the proxy applies it before forwarding, puts the
        // parent's conversation ID back, and the parent's last request is then
        // a prefix of the fork's first. The live cache is measured by
        // scripts/measure_manager_fork_agy.py --normalize. Checked with the
        // crate's TEST-ONLY `manager-feed-poc` feature.
        #[cfg(feature = "manager-feed-poc")]
        {
            use llm_api_proxy::manager_prefix_norm_poc::{AGY_CONVERSATION_ID, Normalizer};
            let mut normalizer = Normalizer::default();
            let mut parent_body = parent_last.body.clone();
            let mut fork_body = fork_first.body.clone();
            let recorded = normalizer.normalize(&mut parent_body);
            ensure!(
                recorded.recorded == [AGY_CONVERSATION_ID] && !recorded.changed(),
                "the parent is the baseline and is forwarded unchanged: {recorded:?}"
            );
            let rewritten = normalizer.normalize(&mut fork_body);
            ensure!(
                rewritten.rewrote == [AGY_CONVERSATION_ID]
                    && rewritten.replaced_id.as_ref().is_some_and(|(from, _)| *from == fork),
                "the fork's own ID is replaced: {rewritten:?}"
            );
            let normalized = compare_fork_prefix(
                format,
                &parent_body,
                "PARENT-ANSWER-2",
                question,
                &fork_body,
            );
            ensure!(
                normalized.parent_prefix_reproduced
                    && normalized.carries_parent_response
                    && normalized.ends_with_question,
                "agy {version}: with G the parent's prefix is reproduced: {normalized:#?}"
            );
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}

/// The Manager's production agy agent (`AgyForkAgent`, `specs/Manager-Agent.md`
/// § "The long-lived ACP agent host", "Forks through the agent's own fork")
/// over a real `agy acp`: a baseline of two turns, two forks of it made
/// through the language server's `ForkConversation`, opened with
/// `session/load` (and `session/set_model` when the fork does not run on the
/// baseline's model) and prompted at once, then closed, which deletes their
/// conversations (`DeleteCascadeTrajectory`).
///
/// Needs agy 1.5.5 or later (`AH_TEST_AGY`, or `agy` on `PATH`).
///
/// @tag e2e
/// @spec specs/Manager-Agent.md#the-long-lived-acp-agent-host
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_the_managers_agy_agent_forks_prompts_and_deletes() -> Result<()> {
    use ah_agents::agent_fork::agy::AgyLanguageServer;
    use ah_rest_server::manager_acp_host::ManagerAcpAgent;
    use ah_rest_server::manager_acp_launch::AgyForkAgent;
    let run = ForkRun::start("mgr-agy-agent", HarnessAgent::AntiGravity).await?;
    let result = async {
        let host = AcpForkHost::start(run.agy_acp()?).await?;
        let agent = AgyForkAgent::new(host, run.work.clone(), run.agy_log());
        let baseline = agent.new_session().await?;
        for n in 1..=2 {
            let turn = agent.prompt(&baseline, &format!("PARENT-TURN-{n}")).await?;
            ensure!(
                turn.text == format!("PARENT-ANSWER-{n}"),
                "baseline turn {n}: {turn:?}"
            );
        }
        let baseline_model = agent.session_model(&baseline);
        info!(?baseline_model, "the baseline's model as agy reports it");
        let (first, second) = tokio::try_join!(agent.fork(&baseline), agent.fork(&baseline))?;
        ensure!(
            first != second && first != baseline && second != baseline,
            "each fork is a conversation of its own: {first}, {second}, {baseline}"
        );
        if let Some(model) = &baseline_model {
            for fork in [&first, &second] {
                ensure!(
                    agent.session_model(fork).as_ref() == Some(model),
                    "the fork {fork} runs on the baseline's model {model}"
                );
            }
        }
        // The forks' turns run at once.
        let (one, two) = tokio::try_join!(
            agent.prompt(&first, "FORK-QUESTION-ya: what do you hold?"),
            agent.prompt(&second, "FORK-QUESTION-yb: what do you hold?"),
        )?;
        ensure!(one.text == "FORK-ANSWER-ya", "first fork: {one:?}");
        ensure!(two.text == "FORK-ANSWER-yb", "second fork: {two:?}");
        agent.close(&first).await;
        agent.close(&second).await;
        // A deleted conversation can no longer be forked; the baseline can.
        let server = AgyLanguageServer::from_log(&run.agy_log(), Duration::from_secs(30)).await?;
        for fork in [&first, &second] {
            ensure!(
                server.fork_conversation(fork, &run.work).await.is_err(),
                "the closed fork {fork} is deleted"
            );
        }
        let again = agent.fork(&baseline).await?;
        let turn = agent.prompt(&again, "FORK-QUESTION-yc: what do you hold?").await?;
        ensure!(turn.text == "FORK-ANSWER-yc", "a later fork: {turn:?}");
        ensure!(agent.is_alive(), "the agent still runs");
        agent.shutdown().await;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}

/// What one agy fork through the production prefix-normalization stage
/// sent: the parent's last request and the fork's first, as the mock saw
/// them, and the stage's ledger records.
struct NormalizedAgyFork {
    version: String,
    question: String,
    parent_last: Captured,
    fork_first: Captured,
    ledger: Vec<serde_json::Value>,
}

/// Run an `agy acp` parent of two turns under the capture wrapper
/// (`llm-api-proxy raw-tls-mitm-launch --prefix-normalization <spec>`, the
/// launch the long-lived ACP agent host makes), routed to the scenario mock,
/// fork it in process (`ForkConversation`), open the fork with ACP
/// `session/load` and ask it a question.
async fn agy_fork_through_the_wrapper(
    run: &ForkRun,
    rules: &[ah_domain_types::prefix_normalization::PrefixRule],
) -> Result<NormalizedAgyFork> {
    use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
    use ah_agents::agent_fork::agy::AgyLanguageServer;
    use ah_domain_types::prefix_normalization::PrefixNormalizationSpec;
    let agy = run.agy_acp()?;
    let mitm = run.dir().join("mitm");
    std::fs::create_dir_all(&mitm)?;
    let spec = PrefixNormalizationSpec {
        rules: rules.to_vec(),
    };
    // agy's Cloud Code endpoint is the wrapper itself, which forwards to the
    // mock; agy trusts the wrapper's CA through SSL_CERT_FILE.
    let child = format!(
        "export SSL_CERT_FILE='{ca}' && exec '{agy}' {args}",
        ca = mitm.join("ca.pem").display(),
        agy = agy.program.display(),
        args = [
            "acp",
            "--cloud_code_endpoint",
            "\"$AH_TEST_MITM_URL\"",
            "--disable-telemetry",
            "--dangerously-skip-permissions",
            "--log-file",
            &format!("'{}'", run.agy_log().display()),
        ]
        .join(" "),
    );
    let config = AcpHostConfig {
        program: resolve_or_build_binary("llm-api-proxy")?,
        args: vec![
            "raw-tls-mitm-launch".into(),
            "--out-dir".into(),
            mitm.display().to_string(),
            // Nothing is intercepted by address: agy names the wrapper as its
            // endpoint (a TEST-NET address that never answers).
            "--origin".into(),
            "192.0.2.1:443".into(),
            "--inherit-child-stdio".into(),
            "--agent".into(),
            "agy".into(),
            "--route".into(),
            format!("127.0.0.1={}", run.base_url()),
            "--child-env-template".into(),
            "AH_TEST_MITM_URL={mitm_url}".into(),
            "--prefix-normalization".into(),
            serde_json::to_string(&spec)?,
            "--".into(),
            "sh".into(),
            "-c".into(),
            child,
        ],
        ..agy
    };
    let host = Arc::new(AcpForkHost::start(config).await?);
    let version = host.agent_version().context("agy reports its version")?.to_string();
    ensure!(
        version == AGY_VERSION,
        "agy is now {version}, but its row was measured on {AGY_VERSION}"
    );
    let parent = host.new_session(&run.work).await?;
    for n in 1..=2 {
        let answer = host.prompt(&parent, &format!("PARENT-TURN-{n}")).await?.text;
        ensure!(
            answer == format!("PARENT-ANSWER-{n}"),
            "parent turn {n}: {answer:?}"
        );
    }
    let server = AgyLanguageServer::from_log(&run.agy_log(), Duration::from_secs(30)).await?;
    let fork = server.fork_conversation(&parent, &run.work).await?;
    host.load_session(&fork, &run.work).await?;
    let question = "FORK-QUESTION-yn: what do you hold?".to_string();
    let answer = host.prompt(&fork, &question).await?.text;
    ensure!(answer == "FORK-ANSWER-yn", "fork: {answer:?}");
    let _exit = host.shutdown(Duration::from_secs(10)).await?;

    let captured = run.captured()?;
    let ledger_text = std::fs::read_to_string(
        mitm.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE),
    )
    .unwrap_or_default();
    let ledger = ledger_text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["kind"] == llm_api_proxy::prefix_normalization::LEDGER_KIND)
        .collect();
    Ok(NormalizedAgyFork {
        version,
        parent_last: last_asking(&captured, "PARENT-TURN-2")?.clone(),
        fork_first: first_fork_request(&captured, &question)?.clone(),
        question,
        ledger,
    })
}

/// `FM-AREQ37`, agy's decided Manager mechanism, through the production
/// prefix-normalization stage (`specs/Active-Proxy.md` § "Prefix
/// normalization (Manager forks)"): the real agy 1.5.5 forks in process
/// behind the capture wrapper, and the scenario mock records what reached
/// it.
///
/// - **Without the fork-notice rule** (only `agy_conversation_id`): the fork
///   reproduces the parent's prefix (its system instruction carries the
///   parent's conversation id again) and its answer, but then sends agy's
///   `<fork_notice>` turn before the question, which continuing forward never
///   sends.
/// - **With both rules** (the Manager's spec): the fork's first request is
///   exactly the parent's last, its answer and the question; the ledger
///   records the notice dropped and the id replaced.
///
/// Needs agy 1.5.5 (`AH_TEST_AGY`, or `agy` on `PATH`) and a current
/// `llm-api-proxy` (`just test-rust-package` builds it).
///
/// ## Mocks
///
/// Only the LLM: the scenario mock stands in for Cloud Code behind the
/// capture wrapper. agy, its language server, the wrapper and the stage are
/// the real ones.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agy_fork_prefix_through_the_production_stage() -> Result<()> {
    use ah_domain_types::prefix_normalization::PrefixRule;
    for (label, rules) in [
        ("mgr-agy-norm-id", vec![PrefixRule::AgyConversationId]),
        (
            "mgr-agy-norm-both",
            vec![PrefixRule::AgyConversationId, PrefixRule::AgyForkNotice],
        ),
    ] {
        let run = ForkRun::start(label, HarnessAgent::AntiGravity).await?;
        let result = async {
            let fork = agy_fork_through_the_wrapper(&run, &rules).await?;
            let version = &fork.version;
            let format = fork.parent_last.format();
            let report = compare_fork_prefix(
                format,
                &fork.parent_last.body,
                "PARENT-ANSWER-2",
                &fork.question,
                &fork.fork_first.body,
            );
            info!(label, ?report, "agy fork through the production stage");
            ensure!(
                report.parent_prefix_reproduced
                    && report.carries_parent_response
                    && report.ends_with_question,
                "agy {version} ({label}): the parent's conversation id is restored, so the \
                 parent's prefix is reproduced: {report:#?}"
            );
            let extra = cache_prefix_parts(format, &fork.fork_first.body)
                .len()
                .checked_sub(cache_prefix_parts(format, &fork.parent_last.body).len())
                .context("the fork's first request is shorter than the parent's last")?;
            let notice_sent = fork.fork_first.text().contains("<fork_notice>");
            let dropped: Vec<u64> = fork
                .ledger
                .iter()
                .filter_map(|record| record["dropped_turns"].as_u64())
                .collect();
            if rules.contains(&PrefixRule::AgyForkNotice) {
                ensure!(
                    !notice_sent && extra == 2,
                    "agy {version} ({label}): the fork sends the parent's prefix, its answer and \
                     the question, nothing else ({extra} parts after the prefix, notice sent: \
                     {notice_sent})"
                );
                ensure!(
                    !dropped.is_empty(),
                    "the ledger records the dropped notice: {:#?}",
                    fork.ledger
                );
            } else {
                ensure!(
                    notice_sent && extra == 3 && dropped.is_empty(),
                    "agy {version} ({label}): without the rule the fork sends its notice before \
                     the question ({extra} parts after the prefix, notice sent: {notice_sent})"
                );
            }
            ensure!(
                fork.ledger.iter().any(|record| record["replaced_conversation_id"].is_object()),
                "the ledger records the id replaced: {:#?}",
                fork.ledger
            );
            Ok(())
        }
        .await;
        match result {
            Ok(()) => run.finish().await?,
            Err(error) => {
                let kept = run.keep().await;
                return Err(error.context(format!("run directory kept at {}", kept.display())));
            }
        }
    }
    Ok(())
}

/// Option E for Codex, on the wire the live measurement uses
/// (`scripts/measure_manager_fork_live.py --path fleet-local`): Codex on Agent Harbor's
/// HTTP-only Responses provider (`AH_CODEX_DISABLE_WEBSOCKETS=1`,
/// `crates/ah-agents/src/codex.rs`), whose endpoint the TLS MITM intercepts
/// through `HTTPS_PROXY` (here `api.openai.com/v1`, the path the mock serves;
/// live it is `chatgpt.com/backend-api/codex`), with the
/// TEST-ONLY feed stage (`llm_api_proxy::manager_feed_poc`, the Responses
/// rule) answering every marked feed. The scenario mock stands in for the
/// provider behind the MITM.
///
/// The baseline is a `codex exec` thread, fed by `codex exec resume` and
/// forked by `codex exec fork --ephemeral`, one process per call, as the live
/// B row was measured. It checks, from what Codex really sent:
///
/// - **answered**: every feed is answered with the stage's fixed reply, which
///   Codex accepts as its turn's answer, and no feed reaches the mock;
/// - **prefix**: each fork's request reproduces the baseline's last feed
///   request (recorded by the stage, since the mock never sees it), then the
///   synthesized reply, then the question;
/// - **reach**: the second fork's request starts with the first fork's
///   inherited prefix, the request the provider last saw before it.
///
/// `prompt_cache_key` is reported, not asserted: Codex keys a fork by its own
/// thread, and whether the provider still reads across keys is a live result.
///
/// Needs `LLM_API_PROXY_BIN` built with `--features manager-feed-poc` (it
/// also serves the mock) and `codex` on `PATH`.
///
/// @tag e2e
#[cfg(feature = "manager-feed-poc")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_codex_feed_turns_answered_by_the_proxy_keep_the_fork_prefix() -> Result<()> {
    use acp_client_runs_scenario::agent_fork_harness::CODEX_MODEL;
    use llm_api_proxy::manager_feed_poc::FEED_REPLY_TEXT;
    use serde_json::Value;

    let proxy_bin = std::path::PathBuf::from(
        std::env::var_os("LLM_API_PROXY_BIN")
            .context("LLM_API_PROXY_BIN must name an llm-api-proxy built with manager-feed-poc")?,
    );
    let run = ForkRun::start("mgr-e-codex-mitm", HarnessAgent::Codex).await?;
    let codex = run.codex_cli()?;
    let ledger = run.dir().join("feed-ledger.jsonl");
    let result = async {
        let mock = run.base_url();
        // One `codex exec` under its own MITM process, as a live call runs.
        let call = |index: usize, sub: Vec<String>, prompt: String| {
            let codex = codex.clone();
            let proxy_bin = proxy_bin.clone();
            let mock = mock.clone();
            let ledger = ledger.clone();
            let dir = run.dir().join(format!("call-{index:02}"));
            async move {
                std::fs::create_dir_all(&dir)?;
                let mut args: Vec<String> = [
                    "raw-tls-mitm-launch",
                    "--origin",
                    "127.0.0.1:9",
                    "--inherit-child-stdio",
                    "--inject-codex-ca",
                ]
                .map(String::from)
                .to_vec();
                args.extend(["--out-dir".into(), dir.join("mitm").display().to_string()]);
                args.extend(["--route".into(), format!("api.openai.com={mock},backend={mock}")]);
                for assignment in [
                    "HTTPS_PROXY=http://{mitm_addr}",
                    "https_proxy=http://{mitm_addr}",
                    "NO_PROXY=localhost,127.0.0.1,::1",
                    "no_proxy=localhost,127.0.0.1,::1",
                ] {
                    args.extend(["--child-env-template".into(), assignment.into()]);
                }
                args.extend(["--".into(), codex.program.display().to_string(), "exec".into()]);
                // Agent Harbor's HTTP-only provider. The mock serves the API's
                // `/v1/responses`, not ChatGPT's `/backend-api/codex/responses`;
                // the body is the same Responses request on both.
                args.extend([
                    "-c".into(),
                    "model_providers.agent_harbor_openai_http={ name = \"Agent Harbor OpenAI \
                     HTTP\", base_url = \"https://api.openai.com/v1\", env_key = \
                     \"OPENAI_API_KEY\", wire_api = \"responses\" }"
                        .into(),
                    "-c".into(),
                    "model_provider=\"agent_harbor_openai_http\"".into(),
                    "-c".into(),
                    format!("model=\"{CODEX_MODEL}\""),
                    "--disable".into(),
                    "responses_websockets".into(),
                    "--disable".into(),
                    "responses_websockets_v2".into(),
                    "--skip-git-repo-check".into(),
                    "--json".into(),
                ]);
                args.extend(sub);
                args.push(prompt);
                let output = tokio::process::Command::new(&proxy_bin)
                    .args(&args)
                    .envs(codex.env(PARENT_KEY))
                    .env("AH_TEST_MANAGER_FEED_MARKER", "MANAGER-JOURNAL-ENTRY")
                    .env("AH_TEST_MANAGER_FEED_LEDGER", &ledger)
                    .env("AH_TEST_MANAGER_FEED_LEDGER_BODIES", "1")
                    .env_remove("HTTPS_PROXY")
                    .env_remove("https_proxy")
                    .env_remove("SSL_CERT_FILE")
                    .current_dir(&codex.work)
                    .stdin(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .output();
                let output = tokio::time::timeout(Duration::from_secs(150), output)
                    .await
                    .context("codex exec under the MITM timed out")??;
                std::fs::write(dir.join("stdout.log"), &output.stdout)?;
                std::fs::write(dir.join("stderr.log"), &output.stderr)?;
                let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                let (mut thread, mut answer) = (None, None);
                for line in stdout.lines() {
                    let Ok(event) = serde_json::from_str::<Value>(line) else {
                        continue;
                    };
                    match event.get("type").and_then(Value::as_str) {
                        Some("thread.started") => {
                            thread = event["thread_id"].as_str().map(str::to_string)
                        }
                        Some("item.completed") if event["item"]["type"] == "agent_message" => {
                            answer = event["item"]["text"].as_str().map(str::to_string)
                        }
                        _ => {}
                    }
                }
                ensure!(
                    output.status.success(),
                    "call {index} exited {:?}; logs in {}",
                    output.status,
                    dir.display()
                );
                Ok::<_, anyhow::Error>((
                    thread.with_context(|| format!("call {index}: no thread id"))?,
                    answer.with_context(|| format!("call {index}: no answer; {}", dir.display()))?,
                ))
            }
        };

        let (thread, answer) = call(0, vec![], "PARENT-TURN-1".into()).await?;
        ensure!(answer == "PARENT-ANSWER-1", "baseline answered {answer:?}");
        let mut index = 1;
        let mut feed = |n: usize| {
            let future = call(index, vec!["resume".into(), thread.clone()], journal_entry(n));
            index += 1;
            async move {
                let (_, answer) = future.await?;
                ensure!(answer == FEED_REPLY_TEXT, "feed {n}: Codex answered {answer:?}");
                Ok::<_, anyhow::Error>(())
            }
        };
        for n in 1..=FIRST_FEEDS {
            feed(n).await?;
        }
        let first_q = "FORK-QUESTION-mx1: decide the first event".to_string();
        let total = FIRST_FEEDS + LATER_FEEDS;
        let fork_args = || vec!["fork".to_string(), thread.clone(), "--ephemeral".to_string()];
        let (_, answer) = call(90, fork_args(), first_q.clone()).await?;
        ensure!(answer == "FORK-ANSWER-mx1", "first fork answered {answer:?}");
        for n in FIRST_FEEDS + 1..=total {
            feed(n).await?;
        }
        let second_q = "FORK-QUESTION-mx2: decide the second event".to_string();
        let (_, answer) = call(91, fork_args(), second_q.clone()).await?;
        ensure!(answer == "FORK-ANSWER-mx2", "second fork answered {answer:?}");

        // What the stage answered, and what reached the mock.
        let fed: Vec<Value> = std::fs::read_to_string(&ledger)?
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;
        ensure!(fed.len() == total, "the stage answered {} feeds, not {total}", fed.len());
        ensure!(fed.iter().all(|record| record["wire"] == "Responses"));
        let captured = run.captured()?;
        ensure!(
            !captured.iter().any(|request| request.asks("MANAGER-JOURNAL-ENTRY")),
            "a feed reached the mock"
        );
        // The ledger is in feed order: record `n - 1` answered entry `n`.
        for n in 1..=total {
            ensure!(
                fed[n - 1]["request"].to_string().contains(&entry_marker(n)),
                "ledger record {} does not ask entry {n}",
                n - 1
            );
        }
        // Technique G (`llm_api_proxy::manager_prefix_norm_poc`, rule
        // `codex_item_id`), applied in the order the requests were sent, as
        // the proxy applies it before forwarding.
        let baseline_request = captured
            .iter()
            .find(|request| request.asks("PARENT-TURN-1"))
            .context("no captured baseline request")?;
        let first_fork = first_fork_request(&captured, &first_q)?;
        let second_fork = first_fork_request(&captured, &second_q)?;
        let mut sent: Vec<Value> = vec![baseline_request.body.clone()];
        sent.extend((1..=FIRST_FEEDS).map(|n| fed[n - 1]["request"].clone()));
        sent.push(first_fork.body.clone());
        sent.extend((FIRST_FEEDS + 1..=total).map(|n| fed[n - 1]["request"].clone()));
        sent.push(second_fork.body.clone());
        let mut normalizer = llm_api_proxy::manager_prefix_norm_poc::Normalizer::default();
        let mut normalized = sent.clone();
        let mut rewrites = 0;
        for body in normalized.iter_mut() {
            if normalizer.normalize(body).changed() {
                rewrites += 1;
            }
        }
        let fork1_at = 1 + FIRST_FEEDS;
        let fork2_at = fork1_at + 1 + LATER_FEEDS;
        let format = first_fork.format();
        let measure = |bodies: &[Value]| {
            let first = compare_fork_prefix(
                format, &bodies[fork1_at - 1], FEED_REPLY_TEXT, &first_q, &bodies[fork1_at],
            );
            let second = compare_fork_prefix(
                format, &bodies[fork2_at - 1], FEED_REPLY_TEXT, &second_q, &bodies[fork2_at],
            );
            // What the provider last saw before the second fork is the first
            // fork's request; its inherited part (without the question) must
            // start the second fork's request.
            let mut inherited = bodies[fork1_at].clone();
            if let Some(items) = inherited.get_mut("input").and_then(Value::as_array_mut) {
                items.pop();
            }
            let prefix = cache_prefix_parts(format, &inherited);
            let parts = cache_prefix_parts(format, &bodies[fork2_at]);
            let reach = prefix.len() < parts.len()
                && prefix.iter().zip(&parts).all(|(a, b)| a.bytes == b.bytes);
            (first, second, reach, parts.len().saturating_sub(prefix.len()))
        };
        let (raw_first, raw_second, raw_reach, items_between) = measure(&sent);
        let (first, second, reach, _) = measure(&normalized);
        let row = serde_json::json!({
            "agent": "codex", "version": agent_version(&codex.program).await?,
            "mechanism": "codex_exec_fork_after_proxy_feed",
            "raw": {"first": raw_first, "second": raw_second, "reach": raw_reach},
            "with_g": {"first": first, "second": second, "reach": reach, "rewritten_requests": rewrites},
            "items_between": items_between,
        });
        let out_dir = std::env::var_os("AH_MANAGER_FORK_MATRIX_OUT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("ah-manager-fork-matrix"));
        std::fs::create_dir_all(&out_dir)?;
        let path = out_dir.join("manager-fork-codex-proxy-feed.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&row)?)?;
        info!(row = %path.display(), "Codex option E row recorded");
        // Without G the forks carry the synthesized replies and the question
        // (asserted); whether their prefix survives depends on the Codex
        // version (recorded: 0.167.1 renames the first developer message per
        // fork process, 0.154.0 also changes the tools and the cache key).
        for (what, report) in [("first", &raw_first), ("second", &raw_second)] {
            ensure!(
                report.carries_parent_response && report.ends_with_question,
                "the {what} fork does not carry the synthesized reply and its question: {report:#?}"
            );
        }
        // With G, on a Codex that keeps the parent's cache key (0.167.1),
        // every fork reproduces the proxy-fed baseline and reaches the last.
        if raw_first.parent_prompt_cache_key == raw_first.fork_prompt_cache_key {
            for (what, report) in [("first", &first), ("second", &second)] {
                ensure!(
                    report.parent_prefix_reproduced
                        && report.carries_parent_response
                        && report.ends_with_question,
                    "with G the {what} fork does not reproduce the proxy-fed baseline: {report:#?}"
                );
            }
            ensure!(
                reach,
                "with G the second fork does not start with the first fork's inherited prefix; {}",
                path.display()
            );
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}

// ---------------------------------------------------------------------------
// FM-AREQ36: the production feed stage, through the launcher the Manager uses
// ---------------------------------------------------------------------------

/// The Claude Code version the proxy-fed baseline rows were measured on
/// (`specs/Manager-Agent.md` § Results (2026-11-14, part 4)).
const CLAUDE_CODE_VERSION: &str = "2.1.322";

/// The model the Manager's Claude Code baselines run on (§ Results
/// (2026-11-16)). Claude Code 2.1.322 sends its requests with adaptive
/// thinking, which carries no budget, so the stage can warm them; for
/// `claude-sonnet-4-5` (the other fork cells' model) it sends a budget, and
/// a baseline on it is never warmed.
const MANAGER_MODEL: &str = "claude-sonnet-5-5";

/// Entries fed to the production-stage baseline before its first fork (the
/// first one starts the conversation) and between its two forks.
const PROD_FIRST_FEEDS: usize = 3;
const PROD_LATER_FEEDS: usize = 2;

/// The smallest fork margin a spec accepts leaves an uncached budget of one
/// block, so every feed turn of more than one new block is warmed.
const WARM_NEARLY_EVERY_FEED_MARGIN: u32 =
    ah_domain_types::manager_feed::ANTHROPIC_CACHE_LOOKBACK_BLOCKS - 1;

/// One proxy-fed baseline driven as the Manager host drives it: every launch
/// is `ah claude … --manager-feed <spec> <prompt> -- <Claude Code args>`, the
/// inner command of the REST executor's `ah agent record -- ah claude …`
/// (`ah_core::agent_executor::get_agent_command`), with the spec and the
/// arguments after `--` from the host's own `ManagerFeedLaunch`
/// (`to_feed_spec`, `cli_args`). Each launch runs the agent under its own
/// transparent-capture wrapper, routed to the scenario mock.
struct FeedBaseline<'a> {
    run: &'a ForkRun,
    ah: std::path::PathBuf,
    proxy: std::path::PathBuf,
    /// The Claude Code binary [`require_measured_claude`] checked, which
    /// `ah claude` is told to run (`AH_CLAUDE_BINARY`); `None` for launches
    /// that must be refused before any agent starts.
    claude: Option<std::path::PathBuf>,
    conversation: String,
    state_dir: std::path::PathBuf,
    /// `Some(margin)` replaces the host's fixed margin in every spec.
    margin: Option<u32>,
    /// The seed script every baseline launch's spec carries (FM-AREQ36, the
    /// seeded start); `None` for an unseeded baseline.
    seed: Option<ah_domain_types::manager_seed::SeedScript>,
    /// Claude Code arguments added after the launch's own.
    extra_args: Vec<String>,
    calls: std::cell::Cell<usize>,
}

/// One `ah` process that ran.
struct Spawned {
    name: String,
    status: std::process::ExitStatus,
    stdout: std::path::PathBuf,
    stderr: std::path::PathBuf,
    capture: std::path::PathBuf,
}

/// What one launch left behind.
struct Launched {
    /// Claude Code's `result` text.
    reply: String,
    /// The launch's capture directory.
    capture: std::path::PathBuf,
}

impl<'a> FeedBaseline<'a> {
    fn new(run: &'a ForkRun, margin: Option<u32>) -> Result<Self> {
        use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
        let state_dir = run.dir().join("feed-state");
        std::fs::create_dir_all(&state_dir)?;
        Ok(Self {
            run,
            ah: resolve_or_build_binary("ah")?,
            proxy: resolve_or_build_binary("llm-api-proxy")?,
            claude: run.claude_cli().ok().map(|cli| cli.program),
            conversation: uuid::Uuid::new_v4().to_string(),
            state_dir,
            margin,
            seed: None,
            extra_args: Vec::new(),
            calls: std::cell::Cell::new(0),
        })
    }

    /// Launch one turn of `kind` with `prompt`, which must succeed.
    async fn launch(
        &self,
        kind: ah_domain_types::manager_feed_launch::ManagerFeedLaunchKind,
        prompt: &str,
    ) -> Result<Launched> {
        ensure!(
            self.claude.is_some(),
            "no Claude Code binary: set AH_TEST_CLAUDE or put claude on PATH"
        );
        let spawned = self.spawn("claude", kind, prompt, true).await?;
        let name = &spawned.name;
        ensure!(
            spawned.status.success(),
            "{name} exited {:?}; stderr in {}",
            spawned.status,
            spawned.stderr.display()
        );
        let stdout = std::fs::read_to_string(&spawned.stdout)?;
        let result: serde_json::Value = stdout
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str(line.trim()).ok())
            .with_context(|| format!("{name}: no JSON result on stdout"))?;
        let reply = result
            .get("result")
            .and_then(serde_json::Value::as_str)
            .with_context(|| format!("{name}: no result text in {result}"))?
            .to_string();
        Ok(Launched {
            reply,
            capture: spawned.capture,
        })
    }

    /// Run `ah <agent> … --manager-feed <spec> <prompt> -- <args>` once, with
    /// request capture on or off, and wait for it.
    async fn spawn(
        &self,
        agent: &str,
        kind: ah_domain_types::manager_feed_launch::ManagerFeedLaunchKind,
        prompt: &str,
        capture_on: bool,
    ) -> Result<Spawned> {
        use ah_domain_types::manager_feed_launch::ManagerFeedLaunch;
        let index = self.calls.get();
        self.calls.set(index + 1);
        let launch = ManagerFeedLaunch {
            conversation: self.conversation.clone(),
            launch: kind,
            state_dir: self.state_dir.clone(),
            // This harness forks without naming the fork's conversation, as
            // a host from before forks named theirs did.
            fork_conversation: None,
            // And in the host fixed directory, with no launch configuration.
            launch_config: None,
        };
        let mut spec = launch.to_feed_spec()?;
        if let Some(margin) = self.margin {
            spec.fork_margin_blocks = margin;
        }
        if spec.role == ah_domain_types::manager_feed::ManagerFeedRole::Baseline {
            spec.seed = self.seed.clone();
        }
        let name = format!("call-{index:02}-{agent}-{}", kind.as_str());
        let capture = self.run.dir().join("capture").join(&name);
        std::fs::create_dir_all(&capture)?;
        let ah_home = self.run.dir().join("ah-home");
        std::fs::create_dir_all(&ah_home)?;
        let home = &self.run.home;
        let mut command = tokio::process::Command::new(&self.ah);
        command
            .args([
                agent,
                "--no-record",
                "--no-sandbox",
                "--working-copy",
                "in-place",
            ])
            .arg("--cwd")
            .arg(&self.run.work)
            // The baseline's session file must be where its forks and
            // resumes look for it, launch after launch.
            .args(["--home-isolation", "host", "--non-interactive"])
            .args(["--output-format", "json", "--model", MANAGER_MODEL])
            .arg("--manager-feed")
            .arg(serde_json::to_string(&spec)?)
            .arg(prompt)
            .args(launch.cli_args(|conversation| {
                // Claude Code's resume as the REST executor renders it: the
                // registry's recipe (`executor::manager_feed_resume_selection`).
                ah_recovery_capability::registry()
                    .native_resume(ah_domain_types::AgentSoftware::Claude)
                    .context("Claude Code's native resume recipe")?
                    .passthrough_args(conversation)
                    .context("Claude Code's resume of the baseline")
            })?)
            .args(&self.extra_args)
            // Nothing of the developer's environment (credentials, proxies,
            // an enclosing session) reaches the launch.
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env(ah_core::AH_TEST_HOME_ENV, home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("AH_HOME", &ah_home)
            .env("ANTHROPIC_API_KEY", PARENT_KEY)
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("DISABLE_AUTOUPDATER", "1")
            // The capture wrapper, routed to the scenario mock; the
            // connect-redirect origins named so nothing resolves the real
            // provider's address.
            .env("AH_REQUEST_CAPTURE", if capture_on { "1" } else { "0" })
            .env(
                "AH_REQUEST_CAPTURE_ROUTES",
                format!("api.anthropic.com={}", self.run.base_url()),
            )
            .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
            .env("AH_REQUEST_CAPTURE_OUT_DIR", &capture)
            .env("AH_LLM_API_PROXY_BIN", &self.proxy)
            .current_dir(&self.run.work)
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(
                self.run.dir().join(format!("{name}.stdout")),
            )?)
            .stderr(std::fs::File::create(
                self.run.dir().join(format!("{name}.stderr")),
            )?)
            .kill_on_drop(true);
        for key in ["TMPDIR", "USER", "LOGNAME"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let shim = acp_client_runs_scenario::workspace_binaries::target_dir().join("debug").join(
            if cfg!(target_os = "macos") {
                "libah_command_trace_shim.dylib"
            } else {
                "libah_command_trace_shim.so"
            },
        );
        if shim.is_file() {
            command.env("AH_CMDTRACE_SHIM_PATH", shim);
        }
        if let Some(claude) = &self.claude {
            command.env("AH_CLAUDE_BINARY", claude);
        }
        if !capture_on {
            // Without capture nothing would route Claude Code to the mock: a
            // launch that is wrongly not refused must reach the mock, where
            // the test sees it, never the real provider.
            command.env("ANTHROPIC_BASE_URL", self.run.base_url());
        }
        let status = tokio::time::timeout(TURN_TIMEOUT, command.status())
            .await
            .with_context(|| format!("{name} timed out"))??;
        Ok(Spawned {
            stdout: self.run.dir().join(format!("{name}.stdout")),
            stderr: self.run.dir().join(format!("{name}.stderr")),
            name,
            status,
            capture,
        })
    }

    /// Start the baseline and feed it entries `1..=PROD_FIRST_FEEDS`, fork,
    /// feed the next [`PROD_LATER_FEEDS`], fork again. Returns every feed's
    /// capture directory, and the record after each fork.
    async fn drive(&self) -> Result<DrivenBaseline> {
        use ah_domain_types::manager_feed_launch::ManagerFeedLaunchKind as Kind;
        let mut feeds = Vec::new();
        let mut forks = Vec::new();
        let mut records = Vec::new();
        let total = PROD_FIRST_FEEDS + PROD_LATER_FEEDS;
        for n in 1..=total {
            let kind = if n == 1 { Kind::Start } else { Kind::Resume };
            let fed = self.launch(kind, &journal_entry(n)).await?;
            ensure!(
                fed.reply == ah_domain_types::manager_feed::FEED_REPLY_TEXT,
                "feed {n}: Claude Code answered {:?}",
                fed.reply
            );
            feeds.push(fed.capture);
            if n == PROD_FIRST_FEEDS || n == total {
                let tag = forks.len() + 1;
                let question = prod_question(tag);
                let fork = self.launch(Kind::Fork, &question).await?;
                ensure!(
                    fork.reply == format!("FORK-ANSWER-mf{tag}"),
                    "fork {tag}: {:?}",
                    fork.reply
                );
                forks.push(fork.capture);
                records.push(self.record()?);
            }
        }
        Ok(DrivenBaseline {
            feeds,
            forks,
            records,
        })
    }

    /// The stage's shared record of this baseline.
    fn record(&self) -> Result<serde_json::Value> {
        let digest = <sha2::Sha256 as sha2::Digest>::digest(self.conversation.as_bytes());
        let name: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = self.state_dir.join(format!("{name}.json"));
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("no feed record at {}", path.display()))?;
        Ok(serde_json::from_str(&text)?)
    }
}

struct DrivenBaseline {
    feeds: Vec<std::path::PathBuf>,
    forks: Vec<std::path::PathBuf>,
    records: Vec<serde_json::Value>,
}

/// The `n`th fork's question.
fn prod_question(n: usize) -> String {
    format!("FORK-QUESTION-mf{n}: decide event {n}")
}

/// The answered feed turns a launch's stage recorded.
fn feed_turns(capture: &std::path::Path) -> Result<Vec<serde_json::Value>> {
    let ledger = capture.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE);
    let text = match std::fs::read_to_string(&ledger) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let mut turns = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let record: serde_json::Value = serde_json::from_str(line)?;
        if record["kind"] == "manager_feed_turn" {
            turns.push(record);
        }
    }
    Ok(turns)
}

/// A fork request's conversation as the Manager reads it: each user turn's
/// own text blocks in full (Claude Code's reminders and its `system`-role
/// environment entry left out; more than one
/// block joined by U+001F, so a duplicated block shows), and each assistant
/// turn's text.
fn fed_conversation(body: &serde_json::Value) -> Vec<String> {
    let texts = |message: &serde_json::Value| -> Vec<String> {
        match &message["content"] {
            serde_json::Value::String(text) => vec![text.clone()],
            serde_json::Value::Array(blocks) => blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    };
    body["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                // Claude Code's own environment section, which it sends as a
                // `system`-role entry after the first user message.
                .filter(|message| message["role"] != "system")
                .map(|message| {
                    let texts = texts(message);
                    if message["role"] == "assistant" {
                        return format!("assistant:{}", texts.join(""));
                    }
                    // The user's own words: every block that is not one of
                    // Claude Code's reminders, in full.
                    let own: Vec<&String> = texts
                        .iter()
                        .filter(|text| !text.trim_start().starts_with("<system-reminder>"))
                        .collect();
                    format!(
                        "user:{}",
                        own.iter().map(|text| text.as_str()).collect::<Vec<_>>().join("\u{1f}")
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What the `n`th fork must carry: every entry fed before it, each answered
/// by the stage, then its question.
fn expected_fork_conversation(fed: usize, question: &str) -> Vec<String> {
    let mut expected = Vec::new();
    for n in 1..=fed {
        expected.push(format!("user:{}", journal_entry(n)));
        expected.push(format!(
            "assistant:{}",
            ah_domain_types::manager_feed::FEED_REPLY_TEXT
        ));
    }
    expected.push(format!("user:{question}"));
    expected
}

/// Whether `later` starts, part for part, with `earlier` without its last
/// message (the question): what the provider cached at `earlier`'s
/// breakpoint, which `later` must reproduce to read it.
fn starts_with_inherited(earlier: &Captured, later: &Captured) -> bool {
    let mut inherited = earlier.body.clone();
    if let Some(messages) = inherited.get_mut("messages").and_then(serde_json::Value::as_array_mut)
    {
        messages.pop();
    }
    let format = earlier.format();
    let prefix = cache_prefix_parts(format, &inherited);
    let parts = cache_prefix_parts(format, &later.body);
    prefix.len() < parts.len()
        && prefix.iter().zip(&parts).all(|(a, b)| a.label == b.label && a.bytes == b.bytes)
}

/// `body` with every message's string `content` written as the one text
/// block it stands for.
///
/// Claude Code sends the turn it is taking with its text as a block array
/// and the same turn, replayed from its session file in a later request, as
/// a string. The Messages API defines a string `content` as shorthand for an
/// array of one `text` block
/// (<https://docs.anthropic.com/en/api/messages>, `messages[].content`), and
/// the provider caches across the two: continuing forward re-sends each
/// earlier turn so and writes only the new turn's tokens
/// (`specs/Manager-Agent.md` § Results (2026-11-14, part 4) and
/// (2026-11-16)).
fn text_blocks(body: &serde_json::Value) -> serde_json::Value {
    let mut body = body.clone();
    if let Some(messages) = body.get_mut("messages").and_then(serde_json::Value::as_array_mut) {
        for message in messages {
            if let Some(text) = message.get("content").and_then(serde_json::Value::as_str) {
                let block = serde_json::json!([{"type": "text", "text": text}]);
                message["content"] = block;
            }
        }
    }
    body
}

/// Check the real Claude Code binary's version against the one measured.
async fn require_measured_claude(run: &ForkRun) -> Result<()> {
    let version = agent_version(&run.claude_cli()?.program).await?;
    ensure!(
        version == CLAUDE_CODE_VERSION,
        "claude is now {version}, but the proxy-fed baseline was measured on \
         {CLAUDE_CODE_VERSION}: re-run this test and the live parity check \
         (specs/Manager-Agent.md § Results), then update CLAUDE_CODE_VERSION"
    );
    Ok(())
}

/// Run `body` with a fresh mock run; keep the run directory on failure.
async fn with_feed_run<F, Fut>(label: &str, body: F) -> Result<()>
where
    F: FnOnce(std::sync::Arc<ForkRun>) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let run = Arc::new(ForkRun::start(label, HarnessAgent::ClaudeCode).await?);
    let result = body(run.clone()).await;
    let run = Arc::try_unwrap(run).map_err(|_| anyhow::anyhow!("the run is still shared"))?;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}

/// FM-AREQ36 end to end, as the Manager launches it: the real Claude Code
/// (`CLAUDE_CODE_VERSION`), started, fed and forked by `ah claude …
/// --manager-feed <spec> <prompt> -- <args>`, each launch under its own
/// capture wrapper with the production feed stage, in front of the scenario
/// mock. The spec and the Claude Code arguments are the Manager host's own
/// (`ManagerFeedLaunch::to_feed_spec`, `cli_args`), unchanged.
///
/// It checks, from what Claude Code and the stage actually did:
///
/// - **answered**: every feed, the conversation's first turn included, is
///   answered with the fixed reply, which Claude Code accepts as its turn's
///   answer;
/// - **warmed when due**: a feed reaches the mock only as the warm call of a
///   turn due for one (more blocks uncached than the host's margin leaves),
///   and no turn records a warm skip: on the Manager's model
///   ([`MANAGER_MODEL`]) Claude Code sends no thinking budget;
/// - **fed prefix**: each fork's first request carries every entry fed before
///   it, each followed by the fixed reply, then its question, and nothing else;
/// - **reach**: the second fork's first request starts, part for part, with
///   the first fork's without its question, where the provider holds the
///   first fork's cache entry;
/// - **record**: each fork's first turn advances the shared record to the
///   baseline it was launched from.
///
/// Through `ah claude`, it also covers the launcher's wiring of the flag
/// (`crates/ah-cli/src/agent/start.rs`): a launch whose stage is lost
/// forwards its feeds to the mock, and one that drops `--manager-feed`
/// does too. Needs Claude Code `CLAUDE_CODE_VERSION` (`AH_TEST_CLAUDE`, or
/// `claude` on `PATH`), and current `ah` and `llm-api-proxy` binaries: run it
/// with `just test-rust-package acp-client-runs-scenario <filter>`, whose
/// helper pre-build provides them (`test-rust-package-focused` runs whatever
/// `target/debug` holds).
///
/// ## Mocks
///
/// Only the LLM: the scenario mock stands in for the provider behind the
/// capture wrapper, as everywhere in this crate. `ah`, the wrapper, the feed
/// stage and Claude Code are the real binaries.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_claude_code_manager_feed_through_ah_claude_keeps_the_fed_prefix() -> Result<()> {
    with_feed_run("mgr-feed-prod", |run| async move {
        require_measured_claude(&run).await?;
        let baseline = FeedBaseline::new(&run, None)?;
        let driven = baseline.drive().await?;

        // Answered, and warmed only when due.
        let captured = run.captured()?;
        // A turn is due for a warm call once more blocks are uncached than the
        // host's margin leaves (`ManagerFeedSpec::uncached_budget_blocks`).
        // On the Manager's model Claude Code sends no thinking budget, so a
        // due turn is warmed (and reaches the mock as `max_tokens: 1`) and
        // none is skipped; one that is not due goes nowhere.
        let budget = u64::from(
            ah_domain_types::manager_feed::ANTHROPIC_CACHE_LOOKBACK_BLOCKS
                - ah_domain_types::manager_feed::DEFAULT_FORK_MARGIN_BLOCKS,
        );
        let mut due_turns = 0;
        for (index, capture) in driven.feeds.iter().enumerate() {
            let turns = feed_turns(capture)?;
            ensure!(
                turns.len() == 1,
                "feed {}: the stage answered {} turns ({})",
                index + 1,
                turns.len(),
                capture.display()
            );
            let turn = &turns[0];
            let uncached = turn["blocks"].as_u64().unwrap_or_default()
                - turn["cached_blocks"].as_u64().unwrap_or_default();
            let due = uncached > budget;
            due_turns += usize::from(due);
            let as_expected = turn.get("warm_skipped").is_none()
                && if due {
                    turn["warm"] == true && turn["warm_call"]["status"] == 200
                } else {
                    turn["warm"] == false && turn.get("warm_call").is_none()
                };
            ensure!(
                as_expected,
                "feed {}: {uncached} blocks uncached against a budget of {budget}: {turn}",
                index + 1
            );
        }
        let warm_calls = captured
            .iter()
            .filter(|request| request.asks("MANAGER-JOURNAL-ENTRY"))
            .collect::<Vec<_>>();
        ensure!(
            warm_calls.len() == due_turns
                && warm_calls.iter().all(|request| request.body["max_tokens"] == 1),
            "a feed reached the mock other than as a due warm call: {} requests for {due_turns} \
             due turns",
            warm_calls.len()
        );
        for capture in &driven.forks {
            ensure!(
                feed_turns(capture)?.is_empty(),
                "a fork's stage answered a turn ({})",
                capture.display()
            );
        }

        // The fed prefix.
        let total = PROD_FIRST_FEEDS + PROD_LATER_FEEDS;
        let first = first_fork_request(&captured, &prod_question(1))?;
        let second = first_fork_request(&captured, &prod_question(2))?;
        for (fork, fed, question) in [
            (first, PROD_FIRST_FEEDS, prod_question(1)),
            (second, total, prod_question(2)),
        ] {
            let carried = fed_conversation(&fork.body);
            let expected = expected_fork_conversation(fed, &question);
            ensure!(
                carried == expected,
                "the fork asking {question:?} carries {carried:#?}, not the fed baseline \
                 {expected:#?}"
            );
        }
        ensure!(
            starts_with_inherited(first, second),
            "the second fork does not start with the first fork's inherited prefix"
        );

        // The record: each fork's first turn records the baseline it was
        // launched from as cached.
        for (index, record) in driven.records.iter().enumerate() {
            ensure!(
                record["cached_blocks"].as_u64() > Some(0)
                    && record["cached_blocks"] == record["fed_blocks"],
                "after fork {}: the record is {record}",
                index + 1
            );
        }
        ensure!(
            driven.records[1]["fed_blocks"].as_u64() > driven.records[0]["fed_blocks"].as_u64(),
            "the record did not advance: {:?}",
            driven.records
        );
        Ok(())
    })
    .await
}

/// The same baseline with the smallest margin, so the stage warms every feed
/// turn that leaves more than one block uncached: here every feed but the
/// first after a fork, which follows a fork's cache entry by one block. A
/// warm call is the feed turn itself, sent upstream with `max_tokens: 1`
/// (`llm_api_proxy::manager_feed::warm_body`): the one view of what the
/// baseline really sent, since an answered feed turn never leaves the
/// wrapper. It checks:
///
/// - **warmed when due**: each feed is answered with the fixed reply, after
///   its warm call exactly when it is due; the last feed before each fork is
///   warmed; and a feed reaches the mock only as a warm call
///   (`max_tokens: 1`, no stream);
/// - **prefix**: each fork's first request reproduces, part for part, the
///   baseline's last fed request before it, then the fixed reply, then its
///   question (`compare_fork_prefix`, a string content read as the one text
///   block it stands for: [`text_blocks`]), so it reads the warm call's
///   entry.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_claude_code_fork_reproduces_the_warmed_feed_request_through_ah_claude() -> Result<()> {
    with_feed_run("mgr-feed-warm", |run| async move {
        require_measured_claude(&run).await?;
        let baseline = FeedBaseline::new(&run, Some(WARM_NEARLY_EVERY_FEED_MARGIN))?;
        let driven = baseline.drive().await?;

        let budget = u64::from(
            ah_domain_types::manager_feed::ANTHROPIC_CACHE_LOOKBACK_BLOCKS
                - WARM_NEARLY_EVERY_FEED_MARGIN,
        );
        let total = PROD_FIRST_FEEDS + PROD_LATER_FEEDS;
        let mut warmed = 0;
        for (index, capture) in driven.feeds.iter().enumerate() {
            let n = index + 1;
            let turns = feed_turns(capture)?;
            ensure!(turns.len() == 1, "feed {n}: the stage answered {turns:?}");
            let turn = &turns[0];
            let due = turn["blocks"].as_u64().unwrap_or_default()
                - turn["cached_blocks"].as_u64().unwrap_or_default()
                > budget;
            let is_warmed = turn["warm"] == true && turn["warm_call"]["status"] == 200;
            ensure!(
                is_warmed == due && turn["warm"] == due,
                "feed {n}: warmed {is_warmed}, due {due}: {turn}"
            );
            ensure!(
                is_warmed || (n != PROD_FIRST_FEEDS && n != total),
                "feed {n}, the last before a fork, was not warmed, so the fork has no fed \
                 request to be compared with: {turn}"
            );
            warmed += usize::from(is_warmed);
        }
        let captured = run.captured()?;
        let fed: Vec<&Captured> = captured
            .iter()
            .filter(|request| request.asks("MANAGER-JOURNAL-ENTRY"))
            .collect();
        ensure!(
            fed.len() == warmed
                && fed.iter().all(|request| {
                    request.body["max_tokens"] == 1 && request.body["stream"] != true
                }),
            "a feed reaches the mock only as its warm call: {} requests for {warmed} warm calls",
            fed.len()
        );

        for (fed, question) in [
            (PROD_FIRST_FEEDS, prod_question(1)),
            (total, prod_question(2)),
        ] {
            let last_feed = last_asking(&captured, &entry_marker(fed))?;
            let fork = first_fork_request(&captured, &question)?;
            let report = compare_fork_prefix(
                last_feed.format(),
                &text_blocks(&last_feed.body),
                ah_domain_types::manager_feed::FEED_REPLY_TEXT,
                &question,
                &text_blocks(&fork.body),
            );
            ensure!(
                report.parent_prefix_reproduced
                    && report.carries_parent_response
                    && report.ends_with_question,
                "the fork asking {question:?} does not reproduce the baseline's last fed \
                 request: {report:#?}"
            );
        }
        Ok(())
    })
    .await
}

/// The launcher's refusals (`crates/ah-cli/src/agent/start.rs`,
/// `manager_feed_launch_check` and the capture check before the agent is
/// prepared): a Manager-feed launch that would run without its feed stage is
/// refused before any agent starts, so no turn of the baseline ever reaches
/// the provider.
///
/// - with request capture off (`AH_REQUEST_CAPTURE=0`), `ah claude` refuses
///   the launch: no capture proxy would run the stage;
/// - `ah codex` refuses `--manager-feed`: the stage reads Anthropic Messages
///   only.
///
/// Neither starts an agent, so the mock serves no request.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_ah_refuses_a_manager_feed_launch_without_its_feed_stage() -> Result<()> {
    use ah_domain_types::manager_feed_launch::ManagerFeedLaunchKind as Kind;
    with_feed_run("mgr-feed-refused", |run| async move {
        let baseline = FeedBaseline::new(&run, None)?;
        for (agent, capture_on, reason) in [
            ("claude", false, "needs the capture proxy"),
            ("codex", true, "for Claude Code launches only"),
        ] {
            let spawned = baseline.spawn(agent, Kind::Start, &journal_entry(1), capture_on).await?;
            let stderr = std::fs::read_to_string(&spawned.stderr)?;
            ensure!(
                !spawned.status.success() && stderr.contains(reason),
                "ah {agent} (capture {capture_on}) was not refused with {reason:?}: exit {:?}, \
                 stderr in {}",
                spawned.status,
                spawned.stderr.display()
            );
        }
        ensure!(
            run.captured()?.is_empty(),
            "a refused launch reached the mock"
        );
        Ok(())
    })
    .await
}

/// The fixed text of the seed's hand-off turn in [`seed_script`].
const SEED_HANDOFF: &str = "SEEDED-HANDOFF";
/// What the test writes into the seeded file just before the launch; an
/// earlier version of the file says [`SEED_STALE`].
const SEED_FRESH: &str = "SEED-BYTES-FRESH";
const SEED_STALE: &str = "SEED-BYTES-STALE";
/// What the first upstream turn's Edit makes of [`SEED_FRESH`].
const SEED_EDITED: &str = "SEED-BYTES-EDITED";
/// The fork's question, which the scenario answers with the Edit.
const SEED_FORK_QUESTION: &str = "SEED-FORK-EDIT: apply the journal edit";

/// One step reading `file`, then the hand-off.
fn seed_script(file: &std::path::Path) -> ah_domain_types::manager_seed::SeedScript {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "agent": "claude",
        "steps": [{
            "text": "Reading the journal.",
            "calls": [{"name": "Read", "input": {"file_path": file}}]
        }],
        "handoff": {"text": SEED_HANDOFF}
    }))
    .expect("a seed script")
}

/// The scenario of the seed e2e: only the fork reaches the mock, and it
/// answers with an Edit of `file`'s fresh bytes, then a closing text.
fn seed_scenario(file: &std::path::Path) -> String {
    format!(
        r#"# Generated by e2e_claude_code_seed_reads_current_bytes_and_hands_off.
name: manager_seed_script
server:
  roles:
    seed_fork:
      promptContains: 'SEED-FORK-EDIT'
timeline:
  - role: seed_fork
    userInputs:
      - relativeTime: 0
        input: '{SEED_FORK_QUESTION}'
  - role: seed_fork
    agentToolUse:
      toolName: editFile
      toolCallId: seed-fork-edit
      args:
        path: '{path}'
        old_string: '{SEED_FRESH}'
        new_string: '{SEED_EDITED}'
  - role: seed_fork
    llmResponse:
      - assistant:
          - relativeTime: 10
            content: 'SEED-FORK-DONE'
"#,
        path = file.display()
    )
}

/// The ledger records of `kind` a launch's stage wrote.
fn ledger_records(capture: &std::path::Path, kind: &str) -> Result<Vec<serde_json::Value>> {
    let ledger = capture.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE);
    let text = match std::fs::read_to_string(&ledger) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| Ok(serde_json::from_str::<serde_json::Value>(line)?))
        .filter(|record| !matches!(record, Ok(record) if record["kind"] != kind))
        .collect()
}

/// The `tool_result` content Claude Code recorded in conversation
/// `conversation`'s transcript (under `home`) for the call `id`.
fn transcript_tool_result(
    home: &std::path::Path,
    conversation: &str,
    id: &str,
) -> Result<Option<String>> {
    let projects = home.join(".claude").join("projects");
    for project in std::fs::read_dir(&projects)
        .with_context(|| format!("no transcripts under {}", projects.display()))?
    {
        let path = project?.path().join(format!("{conversation}.jsonl"));
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let blocks = record
                .pointer("/message/content")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            for block in blocks {
                if block["type"] == "tool_result" && block["tool_use_id"] == id {
                    return Ok(Some(match &block["content"] {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    }));
                }
            }
        }
    }
    Ok(None)
}

/// FM20 (dotfiles BRM5a), the seeded start (`FM-AREQ36`) end to end: the
/// real Claude Code, started by `ah claude … --manager-feed <spec>` whose
/// spec carries a seed script, as the Manager's launcher starts its baseline
/// S. The script's one step reads a file the test rewrote just before the
/// launch; then S is forked, and the fork's first turn, which the stage
/// forwards, edits that file. It checks:
///
/// - **seeded**: the stage answered the start with the step, then the
///   hand-off (ledger `manager_seed_turn`, `manager_seed_handoff`), and
///   Claude Code ended its turn on the hand-off text; nothing of S reached
///   the mock;
/// - **current bytes**: the Read Claude Code ran holds the file as written
///   just before the launch, not its earlier version;
/// - **the first edit applies**: the fork's Edit, which matches the fresh
///   bytes, is applied to the file on disk, with no orientation read first
///   (the scenario answers the fork with the Edit alone).
///
/// The negative control: a seed whose Read names a missing file records
/// `manager_seed_failed`, ends S on the failure text, and S's next turn is
/// refused, never answered or forwarded.
///
/// ## Mocks
///
/// Only the LLM: the scenario mock stands in for the provider; `ah`, the
/// capture wrapper, the feed stage and Claude Code are the real binaries.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_claude_code_seed_reads_current_bytes_and_hands_off() -> Result<()> {
    use ah_domain_types::manager_feed_launch::ManagerFeedLaunchKind as Kind;
    let files = tempfile::Builder::new().prefix("ah-manager-seed-").tempdir()?;
    let journal = files.path().join("journal.org");
    std::fs::write(&journal, format!("* Journal\n{SEED_STALE}\n"))?;
    let scenario = files.path().join("manager_seed.yaml");
    std::fs::write(&scenario, seed_scenario(&journal))?;
    let run = ForkRun::start_with("mgr-seed", HarnessAgent::ClaudeCode, scenario).await?;
    let result = async {
        require_measured_claude(&run).await?;
        // Claude Code's own permissions for the scripted Read and the fork's
        // Edit of a file outside its working directory, with no prompt.
        let extra_args = vec![
            "--permission-mode".to_string(),
            "acceptEdits".to_string(),
            "--add-dir".to_string(),
            files.path().display().to_string(),
        ];
        let mut baseline = FeedBaseline::new(&run, None)?;
        baseline.seed = Some(seed_script(&journal));
        baseline.extra_args = extra_args.clone();

        // The file changes just before the launch.
        std::fs::write(&journal, format!("* Journal\n{SEED_FRESH}\n"))?;
        let start = baseline
            .launch(
                Kind::Start,
                ah_domain_types::manager_seed::SEED_START_PROMPT,
            )
            .await?;
        ensure!(start.reply == SEED_HANDOFF, "S ended on {:?}", start.reply);
        let steps = ledger_records(&start.capture, "manager_seed_turn")?;
        let handoffs = ledger_records(&start.capture, "manager_seed_handoff")?;
        ensure!(
            steps.len() == 1 && steps[0]["step"] == 1 && handoffs.len() == 1,
            "the ledger holds steps {steps:?} and hand-offs {handoffs:?}"
        );
        ensure!(
            ledger_records(&start.capture, "manager_seed_failed")?.is_empty(),
            "the seed failed"
        );
        let reached = run.captured()?;
        ensure!(
            !reached.iter().any(|request| request.asks("Begin the seeded start")),
            "a turn of S reached the mock"
        );

        // The Read holds the bytes written just before the launch.
        let read = transcript_tool_result(
            &run.home,
            &baseline.conversation,
            &ah_domain_types::manager_seed::seed_tool_use_id(0, 0),
        )?
        .context("S's transcript holds no result of the seeded Read")?;
        ensure!(
            read.contains(SEED_FRESH) && !read.contains(SEED_STALE),
            "the seeded Read holds {read:?}"
        );

        // The first upstream turn's edit applies.
        let fork = baseline.launch(Kind::Fork, SEED_FORK_QUESTION).await?;
        ensure!(
            fork.reply == "SEED-FORK-DONE",
            "the fork ended on {:?}",
            fork.reply
        );
        let edited = std::fs::read_to_string(&journal)?;
        ensure!(
            edited == format!("* Journal\n{SEED_EDITED}\n"),
            "the fork's Edit did not apply: the file holds {edited:?}"
        );
        let captured = run.captured()?;
        let first = first_fork_request(&captured, SEED_FORK_QUESTION)?;
        ensure!(
            first.body.to_string().contains(SEED_FRESH),
            "the fork's first request does not carry the seeded Read"
        );

        // The negative control: a seed that cannot read its file fails.
        let mut failing = FeedBaseline::new(&run, None)?;
        failing.seed = Some(seed_script(&files.path().join("missing.org")));
        failing.extra_args = extra_args;
        // Its launches get names (and capture directories) of their own.
        failing.calls.set(10);
        let failed = failing
            .launch(
                Kind::Start,
                ah_domain_types::manager_seed::SEED_START_PROMPT,
            )
            .await?;
        let records = ledger_records(&failed.capture, "manager_seed_failed")?;
        ensure!(
            records.len() == 1
                && records[0]["reason"] == "tool_error"
                && records[0]["tool"] == "Read"
                && ledger_records(&failed.capture, "manager_seed_handoff")?.is_empty(),
            "the failing seed recorded {records:?}"
        );
        ensure!(
            failed.reply.contains("seed failed at step 1"),
            "the failing S ended on {:?}",
            failed.reply
        );
        let before = run.captured()?.len();
        let next = failing.spawn("claude", Kind::Resume, "MANAGER-JOURNAL-ENTRY 01", true).await?;
        ensure!(
            ledger_records(&next.capture, "manager_feed_turn")?.is_empty()
                && ledger_records(&next.capture, "manager_seed_turn")?.is_empty(),
            "a failed seed's next turn was answered"
        );
        ensure!(
            run.captured()?.len() == before,
            "a failed seed's next turn reached the mock"
        );
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run directory kept at {}", kept.display())))
        }
    }
}
