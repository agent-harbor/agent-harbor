// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EP16 (`milestones/2026-10-06-Enabled-Practices.milestones.org`): the
//! substrate triggers an agent's context compaction, carrying instructions
//! where the agent can, and observes every compaction — the ones it triggered
//! and the ones the agent started itself (`specs/Persistent-Agents.md`,
//! Bounding an Accumulating Agent: Compaction).
//!
//! Every test drives **real agent binaries** — Claude Code, Codex (its TUI and
//! its app-server) and Gemini CLI — against the scenario LLM mock
//! (`tests/scenarios/agent-compaction/*.yaml`), through the production code in
//! `ah_agents::agent_compaction`: the agents are launched with its observer
//! hooks (and, for Codex, its `compact_prompt` and hook-trust overrides), the
//! compaction is triggered by `trigger_compaction` typing into the session's
//! PTY (or by the Codex app-server host's `compact_thread`), and what the agents
//! report is paired into records by its observer. What the agents actually
//! sent is read off the proxy's request log.
//!
//! ## Mocks
//!
//! Only the LLM is scripted (the scenario mock, as everywhere in this crate);
//! its `compaction: true` roles answer the compactions. Nothing else is a
//! double: the hooks are the agents' own, run by the agents; the session
//! events are written to a real SQLite database.
//!
//! ## Determinism
//!
//! Requests are routed by key (`test-key-main_agent`) and by what they say (the
//! instructions, or the agent's own summarisation prompt), never by arrival
//! order. Each step waits for an observed condition — the answer on the
//! agent's screen, the hook's report, the TUI's compression notice — and then
//! lets the TUI settle before the next keystroke (`SETTLE` in the harness),
//! because a composer that is re-mounting after a turn drops keystrokes.

use std::time::Duration;

use acp_client_runs_scenario::agent_compaction_harness::{
    CompactionRun, Exchange, INSTRUCTIONS, INSTRUCTIONS_MARKER, TuiAgent, answered_with,
    next_asking, observed_requests, scenario,
};
use acp_client_runs_scenario::agent_types::AgentType as HarnessAgent;
use ah_agents::agent_compaction::observer::{attach_context_tokens, context_tokens};
use ah_agents::agent_compaction::{
    CompactionCapability, CompactionObserver, CompactionProvider, CompactionRecord,
    CompactionSignal, CompactionTrigger, CompactionTriggerMechanism, InstructionCarriage,
    MissingCompactionCapability, compaction_capability,
};
use ah_core::AgentType;
use ah_local_db::Database;
use ah_local_db::compaction_events::{compactions, record_compaction};
use ah_local_db::session_events::SessionEventStore;
use anyhow::{Context, Result, bail, ensure};
use tracing::info;

fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// End a run: delete its directory on success, keep it and name it on failure.
async fn conclude<T>(run: CompactionRun, result: Result<T>) -> Result<T> {
    match result {
        Ok(value) => {
            run.finish().await?;
            Ok(value)
        }
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!(
                "run directory (proxy request log, observer log, terminal transcript) kept at {}",
                kept.display()
            )))
        }
    }
}

/// An agent driven through its TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tui {
    Claude,
    /// Codex's TUI on a custom provider: local compaction.
    Codex,
    Gemini,
}

impl Tui {
    const ALL: [Tui; 3] = [Tui::Claude, Tui::Codex, Tui::Gemini];

    fn label(self) -> &'static str {
        match self {
            Tui::Claude => "claude",
            Tui::Codex => "codex",
            Tui::Gemini => "gemini",
        }
    }

    fn harness_agent(self) -> HarnessAgent {
        match self {
            Tui::Claude => HarnessAgent::ClaudeCode,
            Tui::Codex => HarnessAgent::Codex,
            Tui::Gemini => HarnessAgent::Gemini,
        }
    }

    fn agent(self) -> AgentType {
        match self {
            Tui::Claude => AgentType::ClaudeCode,
            Tui::Codex => AgentType::Codex,
            Tui::Gemini => AgentType::Gemini,
        }
    }

    /// The summary the scenario's compactor answers compaction `n` with.
    fn summary(self, n: u8) -> String {
        format!("{}-SUMMARY-{n}", self.label().to_ascii_uppercase())
    }

    /// The prompt tokens the scenario reports for ANSWER-3: the context the
    /// agent's own threshold is crossed with.
    fn answer_3_context(self) -> u64 {
        match self {
            Tui::Claude => 190_000,
            Tui::Codex | Tui::Gemini => 60_000,
        }
    }

    /// The capability of the row this launch exercises. Codex's provider is
    /// read from the command line it is launched with.
    fn capability(self, run: &CompactionRun) -> CompactionCapability {
        let provider = match self {
            Tui::Claude => CompactionProvider::Anthropic,
            Tui::Codex => CompactionProvider::for_codex_args(&run.codex_local_provider_args()),
            Tui::Gemini => CompactionProvider::Gemini,
        };
        compaction_capability(&self.agent(), provider)
    }
}

/// A TUI session through its manual compaction (and, with `auto`, the
/// agent's own compaction at its threshold):
///
/// TURN-1, TURN-2, the substrate's compaction, TURN-3, and with `auto`
/// TURN-4. ANSWER-3 reports a context past the agent's (lowered) threshold,
/// so the agent compacts on its own by the time TURN-4 is answered: Claude
/// Code and Gemini CLI before sending TURN-4, Codex right after ANSWER-3.
struct Flow {
    tui: TuiAgent,
    capability: CompactionCapability,
    /// The instructions the launch carries (Codex) — the observer records them
    /// for a compaction on a provider that reads them.
    launch_instructions: Option<String>,
}

async fn run_flow(run: &CompactionRun, which: Tui, auto: bool) -> Result<Flow> {
    let capability = which.capability(run);
    let launch_instructions = capability.instructions_at_launch().then(|| INSTRUCTIONS.to_string());
    let tui = match which {
        Tui::Claude => {
            // The auto-compaction window, moved so ANSWER-3's context crosses it.
            let env: &[(&str, &str)] = if auto {
                &[("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "50000")]
            } else {
                &[]
            };
            run.launch_claude(env).await?
        }
        Tui::Codex => {
            let extra: &[&str] = if auto {
                &["-c", "model_auto_compact_token_limit=30000"]
            } else {
                &[]
            };
            run.launch_codex(
                run.codex_local_provider_args(),
                &run.compaction_launch(launch_instructions.as_deref()),
                extra,
            )
            .await?
        }
        Tui::Gemini => {
            let settings = if auto {
                serde_json::json!({"model": {"compressionThreshold": 0.01}})
            } else {
                serde_json::json!({})
            };
            run.launch_gemini(settings).await?
        }
    };
    let flow = async {
        tui.turn("TURN-1", "ANSWER-1").await?;
        tui.turn("TURN-2", "ANSWER-2").await?;
        // The substrate's trigger, with the instructions where the agent takes
        // them per call.
        let per_call = matches!(capability.instructions, InstructionCarriage::PerCall { .. });
        tui.trigger_compaction(per_call.then_some(INSTRUCTIONS)).await?;
        wait_for_ends(run, &tui, which, 1).await?;
        tui.turn("TURN-3", "ANSWER-3").await?;
        if auto {
            tui.turn("TURN-4", "ANSWER-4").await?;
            wait_for_ends(run, &tui, which, 2).await?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = flow {
        let _ = tui.stop().await;
        return Err(error);
    }
    Ok(Flow {
        tui,
        capability,
        launch_instructions,
    })
}

/// Wait until `count` compaction ends were reported: by the end hook where
/// the agent has one, by the TUI's notice for Gemini CLI.
async fn wait_for_ends(
    run: &CompactionRun,
    tui: &TuiAgent,
    which: Tui,
    count: usize,
) -> Result<()> {
    match which {
        Tui::Gemini => tui.wait_for_screen_ends(count).await.map(|_| ()),
        Tui::Claude | Tui::Codex => run.wait_for_hook_ends(count).await.map(|_| ()),
    }
}

/// Every compaction signal of the session: the hooks', and the screen's.
fn signals(run: &CompactionRun, tui: &TuiAgent) -> Result<Vec<CompactionSignal>> {
    let mut signals = run.hook_signals()?;
    signals.extend(tui.screen_signals());
    Ok(signals)
}

/// The exchange that asked for the compaction answered with `summary`, the
/// first request on its result, and the checks of
/// `e2e_compaction_trigger_carries_instructions` on them.
fn check_compaction_exchanges(exchanges: &[Exchange], summary: &str, carried: bool) -> Result<()> {
    let compaction = answered_with(exchanges, summary)?;
    let has_instructions = compaction.request_text().contains(INSTRUCTIONS_MARKER);
    ensure!(
        has_instructions == carried,
        "the compaction request {} {} the instructions, but the capability says they are {}: {}",
        compaction.request_id,
        if has_instructions {
            "carries"
        } else {
            "does not carry"
        },
        if carried { "carried" } else { "not carried" },
        compaction.request_text()
    );
    // The next request is the compacted context: the summary instead of the
    // old history.
    let next = next_asking(exchanges, compaction, "TURN-3")?;
    let text = next.request_text();
    ensure!(
        text.contains(summary),
        "the request after the compaction ({}) does not carry the summary {summary:?}: {text}",
        next.request_id
    );
    ensure!(
        !text.contains("ANSWER-1"),
        "the request after the compaction ({}) still carries the compacted history (ANSWER-1): {text}",
        next.request_id
    );
    Ok(())
}

/// Per agent with a trigger, real binary against the scenario mock; the
/// substrate triggers a compaction with fixed instructions; the mock receives
/// the summarisation request containing those instructions where the matrix
/// says they are carried; the next request after it is the compacted context.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_compaction_trigger_carries_instructions() -> Result<()> {
    init_logging();
    for which in Tui::ALL {
        let run = CompactionRun::start(
            &format!("trigger-{}", which.label()),
            which.harness_agent(),
            &scenario(which.label()),
        )
        .await?;
        let result = async {
            let flow = run_flow(&run, which, false).await?;
            let carried = flow.capability.carries_instructions();
            ensure!(
                flow.capability.can_trigger(),
                "{which:?} has no trigger: {:?}",
                flow.capability
            );
            let records =
                CompactionObserver::new(&flow.capability, flow.launch_instructions.clone())
                    .observe_all(signals(&run, &flow.tui)?);
            flow.tui.stop().await?;
            ensure!(
                records.len() == 1 && records[0].trigger == CompactionTrigger::Manual,
                "{which:?}: expected one manual compaction, observed {records:?}"
            );
            check_compaction_exchanges(&run.exchanges()?, &which.summary(1), carried)
                .with_context(|| format!("{which:?}"))?;
            info!(
                agent = which.label(),
                carried, "compaction triggered and observed"
            );
            Ok(())
        }
        .await;
        conclude(run, result).await?;
    }
    Ok(())
}

/// A substrate-triggered compaction is recorded as `manual` and one the agent
/// starts itself at its own threshold as `auto`, each with start and end and
/// the instructions recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_compaction_observed_manual_and_auto() -> Result<()> {
    init_logging();
    for which in Tui::ALL {
        let run = CompactionRun::start(
            &format!("observed-{}", which.label()),
            which.harness_agent(),
            &scenario(which.label()),
        )
        .await?;
        let result = async {
            let flow = run_flow(&run, which, true).await?;
            let signals = signals(&run, &flow.tui)?;
            flow.tui.stop().await?;
            let mut records =
                CompactionObserver::new(&flow.capability, flow.launch_instructions.clone())
                    .observe_all(signals.clone());
            let triggers: Vec<_> = records.iter().map(|record| record.trigger).collect();
            ensure!(
                triggers == [CompactionTrigger::Manual, CompactionTrigger::Auto],
                "{which:?}: expected a manual then an auto compaction, observed {records:?} \
                 from {signals:?}"
            );
            let exchanges = run.exchanges()?;
            for (record, n) in records.iter().zip([1u8, 2]) {
                ensure!(record.started_at <= record.ended_at, "{record:?}");
                // The compaction's own request fell between its start and end.
                let compaction = answered_with(&exchanges, &which.summary(n))?;
                let at = compaction.requested_at.context("compaction request time")?;
                ensure!(
                    record.started_at <= at && at <= record.ended_at,
                    "{which:?} compaction {n} ran at {at}, outside its observed span {record:?}"
                );
            }
            // The instructions each compaction recorded.
            let expected: [Option<&str>; 2] = match which {
                // Per call: the manual compaction carried them, the agent's
                // own did not.
                Tui::Claude => [Some(INSTRUCTIONS), None],
                // At launch: every local compaction reads compact_prompt.
                Tui::Codex => [Some(INSTRUCTIONS), Some(INSTRUCTIONS)],
                Tui::Gemini => [None, None],
            };
            for (record, expected) in records.iter().zip(expected) {
                ensure!(
                    record.instructions.as_deref().map(str::trim) == expected,
                    "{which:?} {:?} compaction recorded instructions {:?}, expected {expected:?}",
                    record.trigger,
                    record.instructions
                );
            }
            if which == Tui::Codex {
                // What the record says Codex's own compaction carried, it carried.
                let auto = answered_with(&exchanges, &which.summary(2))?;
                ensure!(
                    auto.request_text().contains(INSTRUCTIONS_MARKER),
                    "Codex's auto compaction did not carry compact_prompt: {}",
                    auto.request_text()
                );
            }

            // Context tokens around each compaction, from the typed usage.
            let requests = observed_requests(
                &exchanges,
                &which.agent(),
                flow.launch_instructions.as_deref(),
            );
            // The classifier finds exactly the requests the compactor answered.
            for (request, exchange) in
                requests.iter().zip(exchanges.iter().filter(|e| e.usage().is_some()))
            {
                let answered_by_compactor = exchange.response_text.contains("-SUMMARY-");
                ensure!(
                    request.compaction == answered_by_compactor,
                    "{which:?}: request {} classified compaction={} but answered {:?}",
                    exchange.request_id,
                    request.compaction,
                    exchange.response_text
                );
            }
            for record in &mut records {
                attach_context_tokens(record, &requests);
            }
            let auto = &records[1];
            ensure!(
                auto.context_tokens_before == Some(which.answer_3_context()),
                "{which:?}: the auto compaction's context before should be ANSWER-3's \
                 {} prompt tokens: {auto:?}",
                which.answer_3_context()
            );
            let after =
                auto.context_tokens_after.context("no request after the auto compaction")?;
            ensure!(after < which.answer_3_context(), "{which:?}: {auto:?}");
            let turn_4 = exchanges
                .iter()
                .find(|e| {
                    e.request_text().contains("TURN-4") && !e.response_text.contains("SUMMARY")
                })
                .context("the TURN-4 request")?;
            ensure!(
                Some(after) == turn_4.usage().map(|usage| context_tokens(&usage)),
                "{which:?}: the context after is TURN-4's prompt: {auto:?}"
            );
            ensure!(
                records[0].context_tokens_before.is_some()
                    && records[0].context_tokens_after.is_some(),
                "{records:?}"
            );

            // Recorded as session events, and read back as recorded.
            let db = Database::open_in_memory().await?;
            let store = SessionEventStore::new(db.pool());
            let session = format!("ep16-{}", which.label());
            for record in &records {
                record_compaction(&store, &session, record).await?;
            }
            let stored: Vec<CompactionRecord> = compactions(&store, &session)
                .await?
                .into_iter()
                .map(|(_, record)| record)
                .collect();
            ensure!(stored == records, "stored {stored:?}, recorded {records:?}");
            info!(
                agent = which.label(),
                ?records,
                "manual and auto compactions recorded"
            );
            Ok(())
        }
        .await;
        conclude(run, result).await?;
    }
    Ok(())
}

/// The capability query reports trigger and carried instructions for Claude
/// Code, a trigger without carried instructions for Gemini CLI and for Codex
/// configured for a remote-compaction provider, and both for Codex on a
/// local-compaction provider.
///
/// Each row is established against the real binary: the trigger compacts, and
/// the compaction request carries the instructions exactly where the row says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_compaction_capability_matrix() -> Result<()> {
    init_logging();

    // Claude Code and Gemini CLI, through their TUIs.
    for (which, carried) in [(Tui::Claude, true), (Tui::Gemini, false)] {
        let run = CompactionRun::start(
            &format!("matrix-{}", which.label()),
            which.harness_agent(),
            &scenario(which.label()),
        )
        .await?;
        let result = async {
            let flow = run_flow(&run, which, false).await?;
            flow.tui.stop().await?;
            let capability = &flow.capability;
            check_row(capability, carried, true)?;
            check_compaction_exchanges(&run.exchanges()?, &which.summary(1), carried)
        }
        .await;
        conclude(run, result).await.with_context(|| format!("matrix row {which:?}"))?;
    }

    // Codex, through its app-server, on a local and on a remote provider.
    for remote in [false, true] {
        let label = if remote { "codex_remote" } else { "codex" };
        let run = CompactionRun::start(
            &format!("matrix-{label}"),
            HarnessAgent::Codex,
            &scenario(label),
        )
        .await?;
        let result = async {
            let provider_args = if remote {
                run.codex_login_with_api_key().await?;
                run.codex_openai_provider_args()
            } else {
                run.codex_local_provider_args()
            };
            // compact_prompt is set either way: the provider decides whether
            // Codex reads it.
            let (host, args) = run
                .launch_codex_app_server(provider_args, &run.compaction_launch(Some(INSTRUCTIONS)), &[])
                .await?;
            let provider = CompactionProvider::for_codex_args(&args);
            ensure!(
                provider
                    == if remote {
                        CompactionProvider::ResponsesRemoteCompaction
                    } else {
                        CompactionProvider::ResponsesLocalCompaction
                    },
                "provider {provider:?} from {args:?}"
            );
            let capability = compaction_capability(&AgentType::Codex, provider);
            let thread = host.start_thread(&run.work).await?;
            let outcome = async {
                for (turn, answer) in [("TURN-1", "ANSWER-1"), ("TURN-2", "ANSWER-2")] {
                    let reply = host.turn(&thread, turn).await?;
                    ensure!(reply.text.contains(answer), "{turn}: {reply:?}");
                }
                let compaction = host.compact_thread(&thread).await?;
                ensure!(compaction.started_at <= compaction.ended_at, "{compaction:?}");
                run.wait_for_hook_ends(1).await?;
                let reply = host.turn(&thread, "TURN-3").await?;
                ensure!(reply.text.contains("ANSWER-3"), "TURN-3: {reply:?}");
                Ok(())
            }
            .await;
            let _ = host.shutdown(Duration::from_secs(10)).await;
            outcome?;
            check_row(&capability, !remote, true)?;
            ensure!(
                capability.triggers.contains(&CompactionTriggerMechanism::AppServerRequest {
                    method: "thread/compact/start".to_string()
                }),
                "{capability:?}"
            );
            let records = CompactionObserver::new(&capability, Some(INSTRUCTIONS.to_string()))
                .observe_all(run.hook_signals()?);
            ensure!(records.len() == 1, "{records:?}");
            ensure!(records[0].remote == remote, "{records:?}");
            ensure!(
                records[0].instructions.is_some() == !remote,
                "the record must say the instructions were carried exactly when they were: {records:?}"
            );
            let summary = if remote { "REMOTE-SUMMARY" } else { "CODEX-SUMMARY-1" };
            check_compaction_exchanges(&run.exchanges()?, summary, !remote)
        }
        .await;
        conclude(run, result).await.with_context(|| format!("matrix row {label}"))?;
    }

    // An agent outside the survey: nothing to trigger, nothing carried.
    let goose = compaction_capability(&AgentType::Goose, CompactionProvider::Other);
    ensure!(
        !goose.can_trigger() && !goose.carries_instructions() && !goose.can_observe(),
        "{goose:?}"
    );
    let refusal = goose.check_accumulating_host().unwrap_err();
    ensure!(
        refusal.missing
            == [
                MissingCompactionCapability::Trigger,
                MissingCompactionCapability::CarriedInstructions
            ],
        "{refusal}"
    );
    Ok(())
}

/// A row's capability: `carried` instructions, a trigger and an observer, and
/// the creation-time check that follows from them.
fn check_row(capability: &CompactionCapability, carried: bool, triggered: bool) -> Result<()> {
    ensure!(
        capability.can_trigger() == triggered,
        "trigger: {capability:?}"
    );
    ensure!(capability.can_observe(), "observer: {capability:?}");
    ensure!(
        capability.carries_instructions() == carried,
        "instructions: {capability:?}"
    );
    ensure!(
        capability.verified_version.is_some(),
        "the row names its version: {capability:?}"
    );
    match capability.check_accumulating_host() {
        Ok(()) if carried => Ok(()),
        Err(refusal) if !carried => {
            ensure!(
                refusal.missing == [MissingCompactionCapability::CarriedInstructions],
                "{refusal}"
            );
            ensure!(refusal.to_string().contains("not carried"), "{refusal}");
            Ok(())
        }
        other => bail!("creation-time check {other:?} for {capability:?}"),
    }
}

/// Codex against a mock serving `/responses/compact`; the proxy records the
/// remote compaction request and the capability matrix marks the
/// instructions as not carried.
///
/// Codex 0.154.0 compacts remotely with its `remote_compaction_v2` protocol by
/// default (a `compaction_trigger` item on an ordinary Responses request) and
/// with `POST /responses/compact` when that feature is disabled; both are
/// exercised, and both must be recorded as remote compactions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_compaction_remote_observed_by_proxy() -> Result<()> {
    init_logging();
    for (protocol, extra, label, path) in [
        (
            "v1",
            &["-c", "features.remote_compaction_v2=false"][..],
            "responses_compact",
            "/v1/responses/compact",
        ),
        ("v2", &[][..], "compaction_trigger", "/v1/responses"),
    ] {
        let run = CompactionRun::start(
            &format!("remote-{protocol}"),
            HarnessAgent::Codex,
            &scenario("codex_remote"),
        )
        .await?;
        let result = async {
            run.codex_login_with_api_key().await?;
            let (host, args) = run
                .launch_codex_app_server(
                    run.codex_openai_provider_args(),
                    &run.compaction_launch(Some(INSTRUCTIONS)),
                    extra,
                )
                .await?;
            let capability =
                compaction_capability(&AgentType::Codex, CompactionProvider::for_codex_args(&args));
            let thread = host.start_thread(&run.work).await?;
            let outcome = async {
                host.turn(&thread, "TURN-1").await?;
                host.turn(&thread, "TURN-2").await?;
                host.compact_thread(&thread).await?;
                run.wait_for_hook_ends(1).await?;
                let reply = host.turn(&thread, "TURN-3").await?;
                ensure!(reply.text.contains("ANSWER-3"), "TURN-3: {reply:?}");
                Ok(())
            }
            .await;
            let _ = host.shutdown(Duration::from_secs(10)).await;
            outcome?;

            // The matrix: remote, so the instructions are not carried.
            ensure!(
                capability.provider == CompactionProvider::ResponsesRemoteCompaction,
                "{capability:?}"
            );
            ensure!(
                matches!(&capability.instructions, InstructionCarriage::NotCarried { reason } if reason.contains("remote")),
                "{capability:?}"
            );

            // The proxy recorded exactly one remote compaction, of this
            // protocol, without the instructions compact_prompt holds.
            let exchanges = run.exchanges()?;
            let remote: Vec<&Exchange> =
                exchanges.iter().filter(|e| e.remote_compaction.is_some()).collect();
            ensure!(remote.len() == 1, "remote compactions recorded: {remote:?}");
            let compaction = remote[0];
            ensure!(compaction.remote_compaction.as_deref() == Some(label), "{compaction:?}");
            ensure!(compaction.path.as_deref() == Some(path), "{compaction:?}");
            ensure!(
                !compaction.request_text().contains(INSTRUCTIONS_MARKER),
                "a remote compaction must not carry compact_prompt: {}",
                compaction.request_text()
            );
            ensure!(
                !exchanges.iter().any(|e| e.request_text().contains(INSTRUCTIONS_MARKER)),
                "no request reads compact_prompt on a remote-compaction provider"
            );
            // The compacted context Codex sends next is the provider's.
            let next = next_asking(&exchanges, compaction, "TURN-3")?;
            ensure!(
                next.body.to_string().contains("REMOTE-SUMMARY"),
                "the next request does not echo the compaction item: {}",
                next.request_text()
            );

            // The observer records it as remote, with no instructions.
            let records = CompactionObserver::new(&capability, Some(INSTRUCTIONS.to_string()))
                .observe_all(run.hook_signals()?);
            ensure!(
                records.len() == 1 && records[0].remote && records[0].instructions.is_none(),
                "{records:?}"
            );
            Ok(())
        }
        .await;
        conclude(run, result)
            .await
            .with_context(|| format!("remote compaction {protocol}"))?;
    }
    Ok(())
}
