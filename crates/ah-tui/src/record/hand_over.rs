// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The headless passthrough recorder's forwarder of the live anti-halting
//! monitor's session events, including the commands it hands to a person
//! (ICH1, `specs/Agent-Anti-Halting.md` § "Handing a command to a person").

use super::{EVENT_TAG_SESSION_INFO, PassthroughFeed, forward_passthrough_session_event};
use ah_agents::LiveAntiHaltingInput;
use ah_rest_api_contract::types::SessionEvent;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Duration;
use tracing::warn;

/// Spawn the task that records the live monitor's session events (resume
/// confirmations, hand-overs) in the recording (`feed`) and on the REST
/// socket (`sink`). The recorder stops native producers when the child exits
/// (`stop`, its `session_watcher_stop`) and waits for their feed senders to
/// close, so this one closes on the same signal.
///
/// The recording is closed before the bridge (and its monitor) is shut down,
/// so session end's termination of the taken-over commands would come too
/// late to be recorded. On the stop signal this forwarder therefore has the
/// monitor terminate them first: a command still with a person closes its
/// hand-over item with `command_returned` `killed` (ICH1 D0,
/// `specs/Agent-Anti-Halting.md` § "Handing a command to a person"), which is
/// drained here while the recording is open. The agent has exited by then, so
/// nothing is left to hand a command back to; the monitor itself still stops
/// where it did.
pub(super) fn spawn_anti_halting_forwarder(
    mut events: mpsc::UnboundedReceiver<SessionEvent>,
    feed: PassthroughFeed,
    sink: Option<mpsc::Sender<SessionEvent>>,
    stop: Arc<AtomicBool>,
    monitor: Option<LiveAntiHaltingInput>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(event) => {
                        if let Err(error) = forward_passthrough_session_event(
                            &feed,
                            sink.as_ref(),
                            event,
                            EVENT_TAG_SESSION_INFO,
                        )
                        .await
                        {
                            warn!(%error, "Failed to record an anti-halting session event");
                        }
                    }
                    None => break,
                },
                _ = tick.tick() => {
                    if stop.load(Ordering::SeqCst) {
                        if let Some(monitor) = monitor.as_ref() {
                            monitor.end_taken_over().await;
                        }
                        while let Ok(event) = events.try_recv() {
                            let _ = forward_passthrough_session_event(
                                &feed,
                                sink.as_ref(),
                                event,
                                EVENT_TAG_SESSION_INFO,
                            )
                            .await;
                        }
                        break;
                    }
                }
            }
        }
    })
}
