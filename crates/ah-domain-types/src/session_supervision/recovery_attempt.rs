// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The outcome records of one recovery attempt: the lifecycle of the
//! replacement it launches and the delivery of its recovery instruction
//! (Agent Session Supervision §5 SS-12, §8 SS-14).
//!
//! A recovery attempt belongs to one recovery generation (the obligation's
//! recovery attempt number, which a won claim advances together with the
//! execution epoch, §4 step 5). Its [`RecoveryAttemptState`] says how far the
//! replacement launch got; its [`InstructionDeliveryState`] says what became
//! of the generation's one [`super::RecoveryInstruction`], if the decision
//! selected one.
//!
//! The delivery states encode the at-most-once rule of SS-12:
//!
//! - an instruction is [`InstructionDeliveryState::Persisted`] with its
//!   attempt before anything is sent;
//! - consuming it ([`InstructionDeliveryState::Consumed`]) is one
//!   compare-and-swap per generation, and only its winner sends;
//! - a consumed instruction is resolved from [`InstructionDeliveryEvidence`]:
//!   a transport acceptance or a record of it in a request history makes it
//!   [`InstructionDeliveryState::Delivered`]; when nothing can tell, it is
//!   recorded [`InstructionDeliveryState::Ambiguous`], and it is never
//!   consumed again in its generation;
//! - while an earlier generation's instruction is consumed or ambiguous, no
//!   later generation's instruction is persisted (§5: no recovery input while
//!   a request outcome is ambiguous);
//! - a winning terminal commit or a replacement fence makes an unconsumed
//!   instruction [`InstructionDeliveryState::Cancelled`].
//!
//! There is deliberately no "not delivered" state. Proving that a request was
//! not delivered needs a request history the capability declares
//! authoritative (§6), and no registry entry declares one, so a lost
//! acknowledgement resolves only to delivered or stays ambiguous. AH claims
//! no exactly-once boundary it cannot prove.

use serde::{Deserialize, Serialize};

/// How far one recovery attempt's replacement launch got. The persisted
/// spellings are the `session_recovery_attempts.state` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryAttemptState {
    /// The attempt (and its instruction, if any) is persisted; nothing has
    /// been launched.
    Planned,
    /// The one-shot launch was begun: a replacement may exist from here on.
    Requesting,
    /// The substrate accepted the launch: a replacement exists.
    Accepted,
    /// The replacement was verified and adopted.
    Acknowledged,
    /// The attempt cannot proceed safely; recovery is blocked (SS-3).
    Blocked,
    /// The attempt was cancelled before launch (a terminal commit or a fence
    /// won the durable race).
    Cancelled,
}

impl RecoveryAttemptState {
    pub const ALL: [Self; 6] = [
        Self::Planned,
        Self::Requesting,
        Self::Accepted,
        Self::Acknowledged,
        Self::Blocked,
        Self::Cancelled,
    ];

    /// The persisted spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Requesting => "requesting",
            Self::Accepted => "accepted",
            Self::Acknowledged => "acknowledged",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
        }
    }

    /// The state of a persisted spelling.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }

    /// Whether a replacement execution may exist: the launch was begun.
    pub fn may_have_launched(self) -> bool {
        matches!(self, Self::Requesting | Self::Accepted | Self::Acknowledged)
    }
}

/// What became of a generation's recovery instruction (SS-12). The persisted
/// spellings are the `session_recovery_attempts.instruction_delivery` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionDeliveryState {
    /// Persisted and system-attributed; not consumed.
    Persisted,
    /// Consumed by the generation's one sender; the outcome is not recorded.
    Consumed,
    /// Delivery is proven by a transport acceptance or a request history.
    Delivered,
    /// Reconciliation could not tell whether the instruction was delivered.
    Ambiguous,
    /// Never sent: a terminal commit or a replacement fence won first.
    Cancelled,
}

impl InstructionDeliveryState {
    pub const ALL: [Self; 5] = [
        Self::Persisted,
        Self::Consumed,
        Self::Delivered,
        Self::Ambiguous,
        Self::Cancelled,
    ];

    /// The persisted spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Persisted => "persisted",
            Self::Consumed => "consumed",
            Self::Delivered => "delivered",
            Self::Ambiguous => "ambiguous",
            Self::Cancelled => "cancelled",
        }
    }

    /// The state of a persisted spelling.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }

    /// Whether the instruction was consumed and its outcome is not yet
    /// reconciled (SS-12: query or reconstruct the request history before
    /// sending again).
    pub fn awaits_reconciliation(self) -> bool {
        self == Self::Consumed
    }

    /// Whether an earlier generation's instruction in this state holds back
    /// every later generation's instruction (SS-12). A consumed instruction
    /// awaits reconciliation, and an ambiguous one may have been delivered:
    /// §5 sends no recovery input while a request outcome is ambiguous, so
    /// only proven delivery releases the next instruction.
    pub fn holds_later_instructions(self) -> bool {
        matches!(self, Self::Consumed | Self::Ambiguous)
    }

    /// Whether an earlier generation's instruction in this state blocks the
    /// next generation altogether: it goes to `recovery_blocked` with the
    /// reason `ambiguous_instruction_delivery`, shown to the user, until
    /// someone resolves the ambiguity (SS-12, operator decision 2026-11-23).
    /// Only an instruction reconciled as ambiguous does: a consumed one is
    /// reconciled first, and delivery evidence releases it.
    pub fn blocks_next_generation(self) -> bool {
        self == Self::Ambiguous
    }

    /// The state `evidence` resolves this state to.
    ///
    /// Only a consumed or ambiguous instruction is resolved. A delivered one
    /// stays delivered whatever is reported later (positive evidence is not
    /// withdrawn), and ambiguity never overrides delivery. A persisted
    /// instruction was never sent, so no delivery evidence applies to it, and
    /// a cancelled one never will be.
    pub fn resolved_by(
        self,
        evidence: &InstructionDeliveryEvidence,
    ) -> Result<Self, DeliveryTransitionError> {
        evidence.validate()?;
        match (self, evidence.proves_delivery()) {
            (Self::Consumed | Self::Ambiguous, true) => Ok(Self::Delivered),
            (Self::Consumed | Self::Ambiguous, false) => Ok(Self::Ambiguous),
            (Self::Delivered, true) => Ok(Self::Delivered),
            (Self::Delivered, false) => Err(DeliveryTransitionError::AlreadyDelivered),
            (Self::Persisted, _) => Err(DeliveryTransitionError::NotConsumed),
            (Self::Cancelled, _) => Err(DeliveryTransitionError::Cancelled),
        }
    }
}

/// Where a record of a delivered instruction was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryHistorySource {
    /// AH's own durable session history recorded the delivered message.
    AhSessionHistory,
    /// The agent's native transcript shows the message.
    NativeTranscript,
    /// The provider reported the request.
    ProviderQuery,
}

/// Evidence about the delivery of a consumed instruction (SS-12).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "evidence", rename_all = "snake_case")]
pub enum InstructionDeliveryEvidence {
    /// The transport accepted the request and named its response.
    TransportAccepted { provider_response_identity: String },
    /// A request history records the delivered instruction.
    RecordedInHistory {
        source: DeliveryHistorySource,
        record_id: String,
    },
    /// Nothing available can tell whether the instruction was delivered.
    Undetermined { reason: String },
}

impl InstructionDeliveryEvidence {
    /// Whether the evidence proves delivery.
    pub fn proves_delivery(&self) -> bool {
        !matches!(self, Self::Undetermined { .. })
    }

    /// The response identity a transport acceptance names.
    pub fn provider_response_identity(&self) -> Option<&str> {
        match self {
            Self::TransportAccepted {
                provider_response_identity,
            } => Some(provider_response_identity),
            _ => None,
        }
    }

    pub fn validate(&self) -> Result<(), DeliveryTransitionError> {
        let (value, field) = match self {
            Self::TransportAccepted {
                provider_response_identity,
            } => (provider_response_identity, "provider_response_identity"),
            Self::RecordedInHistory { record_id, .. } => (record_id, "record_id"),
            Self::Undetermined { reason } => (reason, "reason"),
        };
        if value.trim().is_empty() {
            return Err(DeliveryTransitionError::EmptyField(field));
        }
        Ok(())
    }
}

/// A delivery record that the at-most-once rule refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeliveryTransitionError {
    #[error("delivery evidence field `{0}` must not be empty")]
    EmptyField(&'static str),
    #[error("the instruction was never consumed, so it was never sent")]
    NotConsumed,
    #[error("the instruction was cancelled before it was sent")]
    Cancelled,
    #[error("the instruction is already proven delivered")]
    AlreadyDelivered,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepted() -> InstructionDeliveryEvidence {
        InstructionDeliveryEvidence::TransportAccepted {
            provider_response_identity: "response-1".to_string(),
        }
    }

    fn undetermined() -> InstructionDeliveryEvidence {
        InstructionDeliveryEvidence::Undetermined {
            reason: "the acknowledgement was lost".to_string(),
        }
    }

    #[test]
    fn every_delivery_transition_is_the_at_most_once_table() {
        use InstructionDeliveryState::*;
        let history = InstructionDeliveryEvidence::RecordedInHistory {
            source: DeliveryHistorySource::AhSessionHistory,
            record_id: "event-9".to_string(),
        };
        for (from, evidence, expected) in [
            (Consumed, accepted(), Ok(Delivered)),
            (Consumed, history.clone(), Ok(Delivered)),
            (Consumed, undetermined(), Ok(Ambiguous)),
            (Ambiguous, history.clone(), Ok(Delivered)),
            (Ambiguous, undetermined(), Ok(Ambiguous)),
            (Delivered, accepted(), Ok(Delivered)),
            (
                Delivered,
                undetermined(),
                Err(DeliveryTransitionError::AlreadyDelivered),
            ),
            (
                Persisted,
                accepted(),
                Err(DeliveryTransitionError::NotConsumed),
            ),
            (Cancelled, history, Err(DeliveryTransitionError::Cancelled)),
        ] {
            assert_eq!(
                from.resolved_by(&evidence),
                expected,
                "{from:?} {evidence:?}"
            );
        }
        assert_eq!(
            Consumed.resolved_by(&InstructionDeliveryEvidence::Undetermined {
                reason: " ".to_string()
            }),
            Err(DeliveryTransitionError::EmptyField("reason"))
        );
    }

    #[test]
    fn only_proven_delivery_releases_a_later_instruction() {
        use InstructionDeliveryState::*;
        for (state, holds) in [
            (Persisted, false),
            (Consumed, true),
            (Delivered, false),
            (Ambiguous, true),
            (Cancelled, false),
        ] {
            assert_eq!(state.holds_later_instructions(), holds, "{state:?}");
        }
    }

    /// SS-12 (operator decision 2026-11-23): an instruction reconciled as
    /// ambiguous blocks the next generation; no other state does, and every
    /// state that blocks also holds back later instructions.
    #[test]
    fn only_an_ambiguous_delivery_blocks_the_next_generation() {
        for state in InstructionDeliveryState::ALL {
            assert_eq!(
                state.blocks_next_generation(),
                state == InstructionDeliveryState::Ambiguous,
                "{state:?}"
            );
            assert!(!state.blocks_next_generation() || state.holds_later_instructions());
        }
    }

    #[test]
    fn persisted_spellings_round_trip() {
        for state in RecoveryAttemptState::ALL {
            assert_eq!(RecoveryAttemptState::parse(state.as_str()), Some(state));
        }
        for state in InstructionDeliveryState::ALL {
            assert_eq!(InstructionDeliveryState::parse(state.as_str()), Some(state));
        }
        assert_eq!(InstructionDeliveryState::parse("not_delivered"), None);
        let json = serde_json::to_string(&accepted()).expect("serialize");
        assert_eq!(
            serde_json::from_str::<InstructionDeliveryEvidence>(&json).expect("deserialize"),
            accepted()
        );
    }
}
