// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The headless recording's question-pipe events: recorded, sent, and
//! applied to the session's activity state, as the interactive recorder's
//! pipe events are (`specs/Agent-Question-Automation.md` § Delivering to a
//! held question). The pipe itself runs in the control bridge
//! (`crate::passthrough_control_bridge::BridgeQuestions`). Split out of the
//! recorder, which reaches it through `super`.

use std::time::Duration;

use ah_rest_api_contract::SessionEvent;
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::passthrough_control_bridge::{BridgeConfig, BridgeQuestions, recorder_input_writer};

use super::{
    PassthroughFeed, SessionStateFeed, apply_to_state_feed, forward_passthrough_activity,
    forward_state_feed_events, signals_for_pipe_event,
};

/// What [`run_passthrough_question_events`] needs.
struct PassthroughQuestionEvents {
    /// The question pipe's events, from the control bridge.
    events: mpsc::Receiver<SessionEvent>,
    /// The recording.
    feed: PassthroughFeed,
    /// The session's event sink (the REST task-manager socket).
    sink: mpsc::Sender<SessionEvent>,
    /// The session's activity record.
    activity: std::sync::Arc<std::sync::Mutex<ah_agent_activity::ActivityTracker>>,
    /// The session's published state, when the agent has one.
    state_feed: Option<std::sync::Arc<std::sync::Mutex<SessionStateFeed>>>,
    /// Said when the agent exits: the recorder then waits for its feed
    /// senders to close, so this one closes on it.
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Record and send a headless recording's question-pipe events, and apply
/// each one's activity signals, as `emit_question_pipe_events` does for the
/// interactive recorder: a park holds the session waiting on the operator
/// and its resume reopens the turn. Without the signals, the state feed's
/// next `working` would release the park the inbox is meant to list. Ends
/// when the bridge ends or the agent exits.
async fn run_passthrough_question_events(mut config: PassthroughQuestionEvents) {
    async fn pass_on(config: &PassthroughQuestionEvents, event: SessionEvent) {
        let signals = {
            let tracker = config.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            signals_for_pipe_event(&event, &tracker)
        };
        if let Err(error) =
            forward_passthrough_activity(&config.feed, Some(&config.sink), event).await
        {
            warn!(%error, "Failed to forward a native-TUI question event");
        }
        if signals.is_empty() {
            return;
        }
        match config.state_feed.as_deref() {
            Some(feed) => {
                let published = apply_to_state_feed(Some(feed), &config.activity, |_, _| signals);
                forward_state_feed_events(&config.feed, Some(&config.sink), published).await;
            }
            None => {
                let mut tracker =
                    config.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                for signal in signals {
                    tracker.apply(signal);
                }
            }
        }
    }
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            event = config.events.recv() => match event {
                Some(event) => pass_on(&config, event).await,
                None => return,
            },
            _ = tick.tick() => {
                if config.stop.load(std::sync::atomic::Ordering::SeqCst) {
                    while let Ok(event) = config.events.try_recv() {
                        pass_on(&config, event).await;
                    }
                    return;
                }
            }
        }
    }
}

/// The question pipe for a headless recording's control bridge (`config`):
/// it recognizes `agent`'s questions, types into the recorder's `input`, and
/// reports through `events`. It parks what it recognizes for the task
/// manager's inbox and takes the answers sent over the link. No safety gate
/// is armed, so it parks the agent's own safety prompts and never answers
/// one.
pub(super) fn bridge_questions(
    agent: ah_scenario_format::agent_question::QuestionAgent,
    events: mpsc::Sender<SessionEvent>,
    input: mpsc::UnboundedSender<Vec<u8>>,
    auto_answer: bool,
    config: &BridgeConfig,
) -> BridgeQuestions {
    info!(
        ?agent,
        auto_answer, "native-TUI question pipe enabled for the headless recording"
    );
    BridgeQuestions {
        pipe: crate::native_tui_question_pipe::RecorderQuestionPipe::new(
            agent,
            recorder_input_writer(input),
            auto_answer,
            config.session_id.clone(),
            ah_agents::native_tui_question::ScreenSize::new(config.pty_size.0, config.pty_size.1),
        ),
        events,
    }
}

/// Start [`run_passthrough_question_events`] for a headless recording, and
/// return where the bridge's question pipe sends its events.
pub(super) fn spawn_question_events(
    sink: mpsc::Sender<SessionEvent>,
    feed: &PassthroughFeed,
    activity: &std::sync::Arc<std::sync::Mutex<ah_agent_activity::ActivityTracker>>,
    state_feed: &Option<std::sync::Arc<std::sync::Mutex<SessionStateFeed>>>,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> mpsc::Sender<SessionEvent> {
    let (tx, events) = mpsc::channel(64);
    tokio::spawn(run_passthrough_question_events(PassthroughQuestionEvents {
        events,
        feed: feed.clone(),
        sink,
        activity: activity.clone(),
        state_feed: state_feed.clone(),
        stop: stop.clone(),
    }));
    tx
}
