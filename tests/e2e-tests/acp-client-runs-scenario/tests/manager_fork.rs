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

use acp_client_runs_scenario::agent_fork_harness::{Captured, ForkRun, agent_version, last_asking};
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
