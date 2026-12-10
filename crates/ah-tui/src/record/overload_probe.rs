// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's half of the provider probe of an overload-resume wake
//! (HD-AREQ6, `specs/Halt-Discovery.md` → "Probe before prompting").
//!
//! A due wake ([`ah_recorder::overload_resume::OverloadResumeTracker::wake_at`])
//! asks the capture proxy, over the recorder's notification connection, to
//! probe the provider of the episode's held sequence; the proxy answers on
//! that connection alone. [`OverloadProbeLink`] is how the recorder's driver
//! reaches that connection: the notification listener [attaches](OverloadProbeLink::attach)
//! the connection's prober once it connects, and the driver
//! [probes](OverloadProbeLink::probe) through it, getting the outcome the
//! tracker takes ([`ah_recorder::overload_resume::OverloadResumeTracker::probe_result_at`]).

use std::sync::{Arc, OnceLock};

use ah_core::expected_events_client::{OverloadProbeReply, OverloadProber};
use ah_recorder::overload_resume::{OverloadResumeConfig, ProbeOutcome, WakeProbe};

/// The recorder's way to its capture's provider probe. Cloning shares it.
/// Empty until the notification listener attaches its connection; a probe
/// through an empty link is [`ProbeOutcome::Unanswered`], as is one the
/// capture does not answer in time.
#[derive(Clone, Debug, Default)]
pub struct OverloadProbeLink(Arc<OnceLock<OverloadProber>>);

impl OverloadProbeLink {
    /// Probe through `prober`, the recorder's notification connection to the
    /// capture, whose reads deliver the answers. The recording keeps one
    /// such connection, so the first attach stays.
    pub fn attach(&self, prober: OverloadProber) {
        let _ = self.0.set(prober);
    }

    /// Tell the capture that a new agent turn began while the held sequence
    /// `sequence_id` is open (HD-AREQ7 per turn), from a task of its own so
    /// the recorder's loop never waits on the connection. Nothing is sent
    /// before the notification listener attached the connection: the
    /// capture has published no sequence to this recorder then.
    pub fn turn_started(&self, sequence_id: String) {
        let Some(prober) = self.0.get().cloned() else {
            return;
        };
        tokio::spawn(async move {
            if let Err(error) = prober.turn_started(&sequence_id).await {
                tracing::debug!(%error, %sequence_id, "could not tell the capture of the new turn");
            }
        });
    }

    /// Ask the capture to probe the provider of `wake`'s held sequence, as
    /// `wake`'s probe, and wait for the answer for at most
    /// [`OverloadResumeConfig::probe_timeout`]. Returns the outcome to hand
    /// the tracker with `wake.probe_id`, and the capture's reply (status and
    /// detail) for the log.
    pub async fn probe(
        &self,
        wake: &WakeProbe,
        config: &OverloadResumeConfig,
    ) -> (ProbeOutcome, OverloadProbeReply) {
        let reply = match self.0.get() {
            Some(prober) => {
                prober.probe(&wake.sequence_id, wake.probe_id, config.probe_timeout()).await
            }
            None => OverloadProbeReply::unanswered("no capture is attached"),
        };
        (ProbeOutcome::from(reply.outcome), reply)
    }
}

#[cfg(test)]
mod tests {
    //! The link over a real `ExpectedEventsClient` connection. The capture's
    //! end is scripted in the test over an in-memory stream: it answers the
    //! probe frame it reads, or stays silent, which is all a proxy does with
    //! it on this connection. The real proxy's answers are covered in
    //! `llm-api-proxy`'s `tests/overload_probe.rs`, which drives its socket
    //! with this same client.

    use super::*;
    use ah_core::expected_events_client::{
        ExpectedEventRequest, ExpectedEventResponse, ExpectedEventsClient, OverloadProbeResultData,
        overload_probe_outcomes,
    };
    use ssz::{Decode as _, Encode as _};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    fn wake() -> WakeProbe {
        WakeProbe {
            attempt: 1,
            probe_id: 4,
            sequence_id: "seq-1".to_string(),
        }
    }

    fn scaled(first_interval: Duration) -> OverloadResumeConfig {
        OverloadResumeConfig {
            first_interval,
            max_interval: first_interval * 4,
            ..OverloadResumeConfig::default()
        }
    }

    /// No capture attached: the wake's probe is unanswered at once.
    #[tokio::test]
    async fn a_probe_without_a_capture_is_unanswered() {
        let (outcome, reply) = OverloadProbeLink::default()
            .probe(&wake(), &scaled(Duration::from_secs(120)))
            .await;
        assert_eq!(outcome, ProbeOutcome::Unanswered);
        assert!(reply.detail.contains("no capture"), "{}", reply.detail);
    }

    /// The capture answers the probe frame it reads: the link reports its
    /// outcome; a capture that stays silent leaves the probe unanswered after
    /// the configured wait, `first_interval` scaled down here.
    #[tokio::test]
    async fn the_link_reports_the_captures_answer_or_its_silence() {
        let (capture, recorder) = tokio::io::duplex(64 * 1024);
        let mut client = ExpectedEventsClient::from_stream(Box::new(recorder));
        let link = OverloadProbeLink::default();
        link.attach(client.overload_prober());
        // The listener keeps reading the connection, which delivers answers.
        let reader = tokio::spawn(async move { while client.recv_request().await.is_ok() {} });
        let (mut capture_read, mut capture_write) = tokio::io::split(capture);
        let capture_task = tokio::spawn(async move {
            // Answer the first probe `overloaded`; ignore the second.
            for answer in [true, false] {
                let mut len = [0u8; 4];
                capture_read.read_exact(&mut len).await.expect("probe length");
                let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
                capture_read.read_exact(&mut frame).await.expect("probe frame");
                let ExpectedEventResponse::OverloadProbe(probe) =
                    ExpectedEventResponse::from_ssz_bytes(&frame).expect("decode")
                else {
                    panic!("expected a probe frame");
                };
                if answer {
                    let bytes =
                        ExpectedEventRequest::OverloadProbeResult(OverloadProbeResultData {
                            sequence_id: probe.sequence_id,
                            probe_id: probe.probe_id,
                            outcome: overload_probe_outcomes::OVERLOADED,
                            status: 503,
                            detail: b"server_is_overloaded".to_vec(),
                        })
                        .as_ssz_bytes();
                    capture_write
                        .write_all(&(bytes.len() as u32).to_le_bytes())
                        .await
                        .expect("write");
                    capture_write.write_all(&bytes).await.expect("write");
                }
            }
            capture_write
        });
        let config = scaled(Duration::from_millis(300));
        let (outcome, reply) = link.probe(&wake(), &config).await;
        assert_eq!(
            (outcome, reply.status, reply.detail.as_str()),
            (ProbeOutcome::Overloaded, 503, "server_is_overloaded")
        );
        let started = std::time::Instant::now();
        let (outcome, _) = link.probe(&wake(), &config).await;
        assert_eq!(outcome, ProbeOutcome::Unanswered);
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(300) && waited < Duration::from_secs(5),
            "waited the configured time, first_interval: {waited:?}"
        );
        drop(capture_task.await.expect("capture"));
        reader.abort();
    }
}
