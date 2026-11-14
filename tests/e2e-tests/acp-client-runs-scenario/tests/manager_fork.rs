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
    use acp_client_runs_scenario::agent_fork_harness::{CODEX_MODEL, PARENT_KEY};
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
