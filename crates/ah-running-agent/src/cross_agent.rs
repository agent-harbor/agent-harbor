// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Agent and Human Messaging delivery + await (Session-Sharing **M3**).
//!
//! The *directory, addressing, and policy* live in the pure
//! [`ah_rest_api_contract::cross_agent_messaging`] module. This module is the
//! thin **runtime** seam that binds those decisions to the M0 attributed
//! delivery path ([`Session::deliver_as`]) and the M0 park/resume machinery
//! ([`Session::await_input`]):
//!
//! - [`deliver_to_agent`] delivers a resolved cross-agent message *as* a
//!   [`ParticipantKind::PeerAgent`] into the recipient session (resuming it if
//!   dormant, or starting a standing service), so the recipient sees
//!   the agent message tag (`[agent message from … via Agent Harbor, not typed by the operator]`) (or an untrusted envelope across a trust
//!   boundary). This realizes the `deliver_as(from: kind:"agent")` seam M2
//!   flagged.
//! - [`park_and_await_reply`] implements `--await`: the requester parks on the
//!   outstanding request (Dormant-awaiting-input) keyed by a `correlation_id`,
//!   and the correlated reply resumes it. A timeout runs the requester's
//!   autonomy fallback rather than hanging.
//!
//! See `specs/Cross-Agent-Messaging.md`.

use std::time::Duration;

use ah_rest_api_contract::cross_agent_messaging::{
    AutonomyFallback, AutonomyLevel, human_reply_sender, peer_agent_sender, resolve_await_timeout,
};
use ah_rest_api_contract::{Participant, ParticipantTrust};
use tokio::sync::oneshot;

use crate::RunningAgentResult;
use crate::session::{Session, SessionDeliveryOutcome};

/// Deliver a resolved cross-agent message into a recipient agent session, framed
/// as coming from the requester (the agent message tag (`[agent message from … via Agent Harbor, not typed by the operator]`)). Thin wrapper over
/// [`Session::deliver_as`] that constructs the [`ParticipantKind::PeerAgent`]
/// sender with the requester's session id recorded as `origin.peer_session_id`.
///
/// `trust` is the framing the policy layer decided (see
/// `evaluate_message_policy`): `Untrusted` across a trust boundary, else
/// `Trusted`.
pub async fn deliver_to_agent(
    recipient: &mut Session,
    from_session_id: &str,
    from_display: &str,
    trust: ParticipantTrust,
    body: &str,
) -> RunningAgentResult<SessionDeliveryOutcome> {
    let sender = peer_agent_sender(from_session_id, from_display, trust);
    recipient.deliver_as(body, sender).await
}

/// The reply a requester was awaiting, correlated to its request.
#[derive(Clone, Debug)]
pub struct CrossAgentReply {
    /// Display name of the replier (`Windows Builder`, `Dana`, …).
    pub from_display: String,
    /// The replier's session id, for an agent reply (`None` for a human).
    pub from_session: Option<String>,
    /// The AH user id, for a human reply (`None` for an agent).
    pub from_user: Option<String>,
    /// The channel a human reply came back on (`slack`, `email`, …).
    pub channel: Option<String>,
    /// Whether the reply is trusted (a same-domain peer / an org-role human) or
    /// framed untrusted.
    pub trust: ParticipantTrust,
    /// The reply body.
    pub body: String,
}

impl CrossAgentReply {
    /// The [`Participant`] this reply is delivered back *as* into the requesting
    /// session: a [`ParticipantKind::PeerAgent`] for an agent reply, or an
    /// attributed [`ParticipantKind::ChannelParticipant`] for a human reply
    /// (reusing M2's channel-participant attribution).
    pub fn as_participant(&self) -> Participant {
        match &self.from_session {
            Some(session_id) => peer_agent_sender(session_id, &self.from_display, self.trust),
            None => human_reply_sender(
                self.from_user.clone(),
                &self.from_display,
                self.channel.clone(),
                self.trust,
            ),
        }
    }
}

/// The outcome of an awaited cross-agent request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyOutcome {
    /// The correlated reply arrived and resumed the parked session.
    Replied { body: String },
    /// No reply arrived within the timeout; the autonomy fallback ran.
    TimedOut(AutonomyFallback),
}

/// Implement `--await`: park the requesting session on the outstanding request
/// (correlated by `correlation_id`), then wait for the correlated reply.
///
/// - On reply, the parked session is resumed by delivering the reply back
///   through [`Session::deliver_as`] (attributed to the replier), so the agent
///   receives it framed and the resume is recorded — exactly the M0
///   deliver-resumes-a-parked-session path.
/// - On timeout, [`resolve_await_timeout`] maps the requester's [`AutonomyLevel`]
///   to a fallback and the session is left parked for that fallback to act on
///   (it never hangs).
///
/// Resuming a *dormant* parked session requires a [`SessionResumer`] to be
/// attached (the same requirement as any other resume-on-deliver); when the
/// requester is kept live-awaiting instead, the live push path resumes it.
///
/// [`SessionResumer`]: crate::session::SessionResumer
pub async fn park_and_await_reply(
    sender: &mut Session,
    correlation_id: &str,
    timeout: Duration,
    autonomy: AutonomyLevel,
    reply_rx: oneshot::Receiver<CrossAgentReply>,
) -> RunningAgentResult<ReplyOutcome> {
    // Park on the outstanding request (Dormant-awaiting-input), correlated by id.
    sender.await_input(correlation_id.to_string());

    match tokio::time::timeout(timeout, reply_rx).await {
        Ok(Ok(reply)) => {
            // The correlated reply arrived: resume the parked session by
            // delivering the reply back, attributed to the replier.
            let participant = reply.as_participant();
            sender.deliver_as(&reply.body, participant).await?;
            Ok(ReplyOutcome::Replied { body: reply.body })
        }
        // Sender dropped (no reply will ever come) or the timeout elapsed: run
        // the autonomy fallback rather than hanging on the parked request.
        Ok(Err(_)) | Err(_) => Ok(ReplyOutcome::TimedOut(resolve_await_timeout(autonomy))),
    }
}
