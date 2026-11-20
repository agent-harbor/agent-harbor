// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `acp.realTime`: a scenario that opts in is replayed over ACP in real time.
//!
//! Without it a `session/prompt` streams the turn's updates at once and
//! answers, whatever delays the timeline declares; that keeps scenario tests
//! fast, and it stays the default. A client that needs a turn which is still
//! running when it acts (CodeTracer's Stop on an Agent Harbor worktree
//! session) had no way to get one: the mock agent answered within
//! milliseconds. With `realTime` the turn lasts its declared time, and a
//! `session/cancel` during it ends it promptly with `stopReason: cancelled`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_client_protocol::Agent;
use agent_client_protocol_schema::{
    CancelNotification, ClientCapabilities, InitializeRequest, NewSessionRequest, PromptRequest,
    SessionId, StopReason,
};
use ah_scenario_format::{
    AcpConfig, AssistantStep, ContentBlock, InputContent, ResponseElement, Scenario,
    SessionStartData, TimelineEvent, UserInputEntry,
};
use mock_agent::executor::{ScenarioAgent, ScenarioExecutor};
use tokio::sync::mpsc;

/// The declared delay of the turn: long enough to tell from an immediate
/// answer on a loaded host, short enough to keep the test quick.
const DECLARED: Duration = Duration::from_millis(1500);

fn scenario(real_time: Option<bool>) -> Arc<Scenario> {
    Arc::new(Scenario {
        participants: Vec::new(),
        name: "acp_real_time_pacing".into(),
        tags: vec![],
        terminal_ref: None,
        initial_prompt: None,
        repo: None,
        ah: None,
        server: None,
        acp: Some(AcpConfig {
            capabilities: None,
            cwd: None,
            mcp_servers: None,
            unstable: None,
            models: None,
            real_time,
        }),
        rules: None,
        timeline: vec![
            TimelineEvent::UserInputs {
                user_inputs: vec![UserInputEntry {
                    as_actor: None,
                    relative_time: 0,
                    input: InputContent::Text("work for a while".into()),
                    target: None,
                    meta: None,
                    expected_response: None,
                }],
            }
            .into(),
            TimelineEvent::SessionStart {
                meta: None,
                session_start: SessionStartData {
                    session_id: Some("sess".into()),
                    expected_prompt_response: None,
                },
            }
            .into(),
            TimelineEvent::LlmResponse {
                meta: None,
                llm_response: vec![ResponseElement::Assistant {
                    assistant: vec![AssistantStep {
                        relative_time: 0,
                        content: ContentBlock::Text("started".into()),
                    }],
                }],
            }
            .into(),
            TimelineEvent::AdvanceMs {
                base_time_delta: DECLARED.as_millis() as u64,
            }
            .into(),
            TimelineEvent::LlmResponse {
                meta: None,
                llm_response: vec![ResponseElement::Assistant {
                    assistant: vec![AssistantStep {
                        relative_time: 0,
                        content: ContentBlock::Text("done".into()),
                    }],
                }],
            }
            .into(),
        ],
        expect: None,
        fleet: None,
    })
}

async fn started_agent(real_time: Option<bool>) -> Arc<ScenarioAgent> {
    let executor = ScenarioExecutor::new(scenario(real_time));
    let transcript = executor.to_acp_transcript(None, None, None, None);
    let agent = ScenarioAgent::new(transcript);
    let (tx, mut rx) = mpsc::unbounded_channel();
    agent.set_notifier(tx).await;
    // Drain the updates; these tests time the turn, not its content.
    tokio::task::spawn_local(async move { while rx.recv().await.is_some() {} });
    agent
        .initialize(InitializeRequest {
            protocol_version: agent_client_protocol_schema::VERSION,
            client_capabilities: ClientCapabilities::default(),
            meta: None,
        })
        .await
        .expect("initialize");
    agent
        .new_session(NewSessionRequest {
            mcp_servers: vec![],
            cwd: std::path::PathBuf::from("/tmp"),
            meta: None,
        })
        .await
        .expect("new_session");
    agent
}

fn prompt() -> PromptRequest {
    PromptRequest {
        session_id: SessionId(Arc::from("sess")),
        prompt: vec![],
        meta: None,
    }
}

#[tokio::test]
async fn a_paced_turn_lasts_its_declared_time() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let agent = started_agent(Some(true)).await;
            let started = Instant::now();
            let response = agent.prompt(prompt()).await.expect("prompt");
            let elapsed = started.elapsed();
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            assert!(
                elapsed >= DECLARED,
                "a realTime turn must last its declared {DECLARED:?}; it answered after {elapsed:?}"
            );
        })
        .await;
}

#[tokio::test]
async fn a_cancel_during_a_paced_turn_ends_it_promptly() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let agent = started_agent(Some(true)).await;
            let canceller = agent.clone();
            let cancel_after = Duration::from_millis(300);
            let started = Instant::now();
            let (response, cancelled_at) = tokio::join!(agent.prompt(prompt()), async move {
                tokio::time::sleep(cancel_after).await;
                let at = Instant::now();
                canceller
                    .cancel(CancelNotification {
                        session_id: SessionId(Arc::from("sess")),
                        meta: None,
                    })
                    .await
                    .expect("cancel");
                at
            });
            let answered = Instant::now();
            let response = response.expect("prompt");
            assert_eq!(response.stop_reason, StopReason::Cancelled);
            // The turn ends within a bound of the cancel, well before its
            // declared end.
            let after_cancel = answered.duration_since(cancelled_at);
            assert!(
                after_cancel < Duration::from_millis(500),
                "a cancelled realTime turn must end promptly; it answered {after_cancel:?} \
                 after the cancel"
            );
            assert!(
                started.elapsed() < DECLARED,
                "the cancelled turn ran for its whole declared time ({:?})",
                started.elapsed()
            );
        })
        .await;
}

#[tokio::test]
async fn without_real_time_the_turn_answers_at_once() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let agent = started_agent(None).await;
            let started = Instant::now();
            let response = agent.prompt(prompt()).await.expect("prompt");
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            assert!(
                started.elapsed() < DECLARED,
                "a turn without realTime must not wait out its timeline; it took {:?}",
                started.elapsed()
            );
        })
        .await;
}
