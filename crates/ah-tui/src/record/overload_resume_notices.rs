// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the recorder tells others about its overload-resume episodes
//! (HD-AREQ6, H6 D6, `specs/Halt-Discovery.md` § "The recorder resumes the
//! session"): the Class 1 line of an episode that ran out of attempts, and
//! the session's one overload-resume rule, which the silence policy reads
//! to link a silence the overload explains instead of raising a second
//! alarm.
//!
//! The rule is built here, before the notification listener starts, so the
//! listener's silence policy, the recording session and the driver all hold
//! the same [`OverloadResumeMonitor`] (it is shared by cloning).

use std::sync::Arc;
use std::time::Duration;

use ah_notification_routing::{OverloadResumeExhausted, ProxySilenceNotifier};
use ah_recorder::overload_resume::{
    OverloadResumeConfig, OverloadResumeEpisode, OverloadResumeMonitor,
};
use tracing::{info, warn};

/// The recording's overload-resume rule, under the launcher's
/// `[anti_halting.overload_resume]` or, without one, the spec's defaults.
pub(crate) fn rule(config: Option<&OverloadResumeConfig>) -> OverloadResumeMonitor {
    OverloadResumeMonitor::new(config.cloned().unwrap_or_default())
}

/// The Class 1 line's content for an exhausted `episode`.
pub(crate) fn exhausted_notice(episode: &OverloadResumeEpisode) -> OverloadResumeExhausted {
    OverloadResumeExhausted {
        episode_id: episode.id.clone(),
        attempts: episode.attempts,
        held: Duration::from_millis(episode.held_ms),
    }
}

/// Publish one `overload.resume.exhausted` line through `notifier` for each
/// episode `monitor` closes as `attempts_exhausted`, from a task of its own
/// so the recorder's loop never waits on the queue. Without a notifier (no
/// notification channel for this session) the episode's AHR close is the
/// only record, and the recorder says so once per episode.
///
/// The task ends when the last clone of `monitor` is dropped.
pub(crate) fn spawn_exhaustion_alarm(
    monitor: &OverloadResumeMonitor,
    notifier: Option<Arc<dyn ProxySilenceNotifier>>,
) -> tokio::task::JoinHandle<()> {
    let mut exhausted = monitor.subscribe_exhaustion();
    tokio::spawn(async move {
        while let Some(episode) = exhausted.recv().await {
            let notice = exhausted_notice(&episode);
            let Some(notifier) = notifier.as_ref() else {
                info!(
                    episode = %notice.episode_id,
                    attempts = notice.attempts,
                    "overload resume gave up on this session; it has no notification channel, \
                     so the episode's close in the AHR is the only record"
                );
                continue;
            };
            if let Err(error) = notifier.publish_overload_resume_exhausted(&notice).await {
                warn!(
                    episode = %notice.episode_id,
                    %error,
                    "Could not publish the exhausted overload resume on the notification channel"
                );
            }
        }
    })
}

#[cfg(test)]
mod tests {
    //! The alarm over a real monitor and its real exhaustion transition.
    //!
    //! Mock, justified: the notifier records what it was asked to publish
    //! instead of writing a queue. The production notifier's queue write is
    //! covered by `ah-notification-routing`'s
    //! `test_an_exhausted_overload_resume_is_one_class_one_line`, and the
    //! whole chain by `codex_overload_resume_episode.rs`'s exhaustion cell.

    use super::*;
    use ah_notification_routing::{InvestigationVerdict, ProxySilence};
    use ah_recorder::overload_resume::{EpisodeCloseReason, ProbeOutcome};
    use ah_rest_api_contract::types::{
        AwaitingInputKind, OVERLOAD_HOLD_PHASE_HANDED_OFF, SessionEvent,
        SessionProxyOverloadHoldEvent,
    };

    #[derive(Default)]
    struct Published(std::sync::Mutex<Vec<OverloadResumeExhausted>>);

    #[async_trait::async_trait]
    impl ProxySilenceNotifier for Published {
        async fn publish_silence(&self, _: &ProxySilence) -> Result<(), String> {
            Ok(())
        }
        async fn withdraw_silence(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        async fn publish_verdict(&self, _: &InvestigationVerdict) -> Result<(), String> {
            Ok(())
        }
        async fn publish_overload_resume_exhausted(
            &self,
            exhausted: &OverloadResumeExhausted,
        ) -> Result<(), String> {
            self.0.lock().expect("published").push(exhausted.clone());
            Ok(())
        }
    }

    fn open_episode(monitor: &OverloadResumeMonitor) {
        monitor.observe_at(
            &SessionEvent::ProxyOverloadHold(SessionProxyOverloadHoldEvent {
                sequence_id: b"seq".to_vec(),
                phase: OVERLOAD_HOLD_PHASE_HANDED_OFF.as_bytes().to_vec(),
                outcome: Vec::new(),
                transport: b"mitm-http".to_vec(),
                attempts: 1,
                waited_ms: 50,
                retry_after_secs: 1,
                handoffs: 2,
                held_ms: 90_000,
                timestamp: 1,
            }),
            0,
        );
        monitor.observe_at(
            &SessionEvent::session_awaiting_input_kind(
                "codex-task-complete",
                AwaitingInputKind::TurnEnded,
                2,
            ),
            0,
        );
    }

    /// An exhausted episode is published once, naming the episode, its
    /// attempts and the held time; an episode closed otherwise is not.
    #[tokio::test]
    async fn an_exhausted_episode_is_published_once() {
        let monitor = rule(Some(&OverloadResumeConfig {
            max_attempts: 1,
            ..OverloadResumeConfig::default()
        }));
        let published = Arc::new(Published::default());
        let alarm = spawn_exhaustion_alarm(&monitor, Some(published.clone()));

        open_episode(&monitor);
        monitor.with_tracker(|tracker| tracker.close_at(EpisodeCloseReason::HumanInput, 5));
        open_episode(&monitor);
        let wake = monitor.with_tracker(|tracker| tracker.wake_at(u64::MAX)).expect("due");
        monitor.with_tracker(|tracker| {
            tracker.probe_result_at(wake.probe_id, ProbeOutcome::Overloaded, 10)
        });
        monitor.with_tracker(|tracker| tracker.close_at(EpisodeCloseReason::SessionEnded, 11));
        drop(monitor);
        alarm.await.expect("the alarm ends with the monitor");

        assert_eq!(
            *published.0.lock().expect("published"),
            vec![OverloadResumeExhausted {
                episode_id: "seq#2".to_string(),
                attempts: 1,
                held: Duration::from_secs(90),
            }]
        );
    }
}
