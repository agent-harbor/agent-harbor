// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **default-deny admission allowlist** for the agent notification
//! channel (`specs/Agent-Notification-Channel.md` § "Delivery policy —
//! what is admitted").
//!
//! This is the one place in the notification subsystem whose posture is
//! the opposite of the router's.  Routes exist to deliver broadly to
//! humans, who can skim and ignore; an agent cannot.  Every delivered
//! line spends the parent's context, so the baseline an admitted kind has
//! to beat is **zero notifications** — which is what an agent working
//! with sub-agents gets today and copes with.
//!
//! Two properties are load-bearing, and both are encoded in the types
//! rather than left to a publisher's judgement:
//!
//!   1. **Default-deny.** A fresh [`AdmissionAllowlist`] admits nothing.
//!      A kind is delivered because it was registered, never because it
//!      was not forbidden.
//!   2. **Exactly four classes.** [`AdmissionClass`] is a closed enum, so
//!      a kind cannot be registered into an ad-hoc group invented at the
//!      call site.  Adding a *class* is a spec change and a compile
//!      error until the spec changes; adding a *kind* is one call, which
//!      is the intended friction level — the failure mode for this
//!      channel is not one bad event but a slow accumulation of
//!      individually defensible ones.

use crate::agent_event::EventKind;
use std::collections::BTreeMap;

/// The classes the spec admits: its three approved ones, and class 4
/// (proposed, ANC-AREQ3).  Nothing outside them reaches an agent; it is
/// routed to human sinks only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdmissionClass {
    /// Class 1 — halting and stall detection (`Agent-Anti-Halting.md`).
    /// The one thing an agent provably cannot detect for itself from
    /// outside: a stalled session keeps its pane, its process tree and
    /// its workspace, so every cheap external signal stays green.  A
    /// safety prompt Agent Harbor's acceptance gate refused to answer
    /// (`Agent-Safety-Prompts.md`) is here for the same reason: the
    /// session has stopped and will not be answered by the substrate.
    HaltingAndStalls,
    /// Class 2 — progress from sessions this agent spawned.  Admitted
    /// only where the parent would otherwise act on stale information or
    /// wait indefinitely.
    SpawnedSessionProgress,
    /// Class 3 — messages addressed to this agent, where the sender is by
    /// construction waiting for the recipient to act.  These events carry a
    /// **pointer, not content**: the responder, the id of the request they
    /// answer, and the command that retrieves it.  The human's words stay
    /// behind that command boundary, which is why the event itself is
    /// [`Trust::Substrate`](crate::model::Trust::Substrate) — Agent Harbor
    /// wrote every byte of it.  Inlining the reply and labelling it
    /// `External` was the earlier design, and it was weaker: it left the
    /// protection depending on a framing convention holding.  Authority
    /// comes from a resolvable id, never from the event's
    /// prose.
    MessagesAddressedToThisAgent,
    /// Class 4 — duties the operator assigned to a responsibility
    /// (`Agent-Notification-Channel.md` § "4. Duties the operator assigned
    /// to a responsibility", ANC-AREQ3, proposed).  Admitted only for the
    /// session holding the responsibility a notification is addressed to,
    /// as one standing pointer per responsibility whose text Agent Harbor
    /// composes; the producer's payload stays behind `ah notify show`.
    /// It never falls through to a person.
    ResponsibilityDuties,
}

impl AdmissionClass {
    /// Every class, so a caller can enumerate the registry without
    /// hard-coding the list.
    pub const ALL: [Self; 4] = [
        Self::HaltingAndStalls,
        Self::SpawnedSessionProgress,
        Self::MessagesAddressedToThisAgent,
        Self::ResponsibilityDuties,
    ];

    /// The class number the spec uses in prose ("class 1", "class 2").
    #[must_use]
    pub fn number(&self) -> u8 {
        match self {
            Self::HaltingAndStalls => 1,
            Self::SpawnedSessionProgress => 2,
            Self::MessagesAddressedToThisAgent => 3,
            Self::ResponsibilityDuties => 4,
        }
    }

    /// Stable machine-readable name.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::HaltingAndStalls => "halting_and_stalls",
            Self::SpawnedSessionProgress => "spawned_session_progress",
            Self::MessagesAddressedToThisAgent => "messages_addressed_to_this_agent",
            Self::ResponsibilityDuties => "duties_assigned_to_a_responsibility",
        }
    }
}

impl std::fmt::Display for AdmissionClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "class {} ({})", self.number(), self.as_str())
    }
}

/// Why a kind was refused admission to the agent notification channel.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    /// The kind is not in the allowlist.  The message names the kind,
    /// because the whole point of a default-deny channel is that the
    /// refusal is diagnosable without reading the allowlist source.
    #[error(
        "notification kind `{kind}` is not admitted to the agent notification channel: \
         the channel is default-deny and this kind is registered in none of its \
         classes (see specs/Agent-Notification-Channel.md § \"Delivery policy\"); \
         it is routed to human sinks only"
    )]
    NotAdmitted { kind: EventKind },
}

/// The allowlist itself: kind → class.
///
/// Cheap to clone.  Registration is intentionally a plain method rather
/// than a config file: a kind is admitted because a specific detector
/// exists behind it, which is a code-and-spec fact, not a deployment
/// knob.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdmissionAllowlist {
    by_kind: BTreeMap<EventKind, AdmissionClass>,
}

impl AdmissionAllowlist {
    /// A fresh, **empty** allowlist — nothing is admitted.
    ///
    /// M1 deliberately registers no kinds: the producers land in M3
    /// (`session.finished`, `session.slow`, both class 2) and register
    /// themselves there.  An empty allowlist is the honest starting
    /// state, and it is also what makes the default-deny posture
    /// testable rather than asserted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `kind` in `class`.  Returns the class it was previously
    /// registered in, when any, so a caller can notice a double
    /// registration that moves a kind between classes.
    pub fn register(&mut self, kind: EventKind, class: AdmissionClass) -> Option<AdmissionClass> {
        self.by_kind.insert(kind, class)
    }

    /// The class `kind` is admitted under, or [`AdmissionError`].
    pub fn admit(&self, kind: &EventKind) -> Result<AdmissionClass, AdmissionError> {
        self.by_kind
            .get(kind)
            .copied()
            .ok_or_else(|| AdmissionError::NotAdmitted { kind: kind.clone() })
    }

    /// Whether `kind` is admitted.  Prefer [`Self::admit`] on a delivery
    /// path so the refusal carries the kind.
    #[must_use]
    pub fn is_admitted(&self, kind: &EventKind) -> bool {
        self.by_kind.contains_key(kind)
    }

    /// Every registered kind in `class`, sorted.
    #[must_use]
    pub fn kinds_in(&self, class: AdmissionClass) -> Vec<EventKind> {
        self.by_kind
            .iter()
            .filter(|(_, registered)| **registered == class)
            .map(|(kind, _)| kind.clone())
            .collect()
    }

    /// Number of registered kinds across all classes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_kind.len()
    }

    /// `true` when nothing is registered — the default-deny ground state.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_kind.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(raw: &str) -> EventKind {
        EventKind::new(raw).expect("valid kind")
    }

    #[test]
    fn a_fresh_allowlist_admits_nothing() {
        let allowlist = AdmissionAllowlist::new();
        assert!(allowlist.is_empty());
        for candidate in [
            "session.finished",
            "session.slow",
            "workflow.milestone_landed",
        ] {
            assert!(!allowlist.is_admitted(&kind(candidate)));
        }
    }

    #[test]
    fn the_refusal_names_the_kind() {
        let error = AdmissionAllowlist::new()
            .admit(&kind("session.commit"))
            .expect_err("default-deny");
        assert!(
            error.to_string().contains("session.commit"),
            "refusal must name the kind: {error}"
        );
    }

    #[test]
    fn registration_admits_into_exactly_one_class() {
        let mut allowlist = AdmissionAllowlist::new();
        assert_eq!(
            allowlist.register(kind("session.slow"), AdmissionClass::SpawnedSessionProgress),
            None
        );
        assert_eq!(
            allowlist.admit(&kind("session.slow")),
            Ok(AdmissionClass::SpawnedSessionProgress)
        );
        // Re-registering into another class reports the prior one rather
        // than silently leaving the kind in two classes.
        assert_eq!(
            allowlist.register(kind("session.slow"), AdmissionClass::HaltingAndStalls),
            Some(AdmissionClass::SpawnedSessionProgress)
        );
        assert_eq!(allowlist.len(), 1);
        assert_eq!(
            allowlist.kinds_in(AdmissionClass::HaltingAndStalls),
            vec![kind("session.slow")]
        );
        assert!(allowlist.kinds_in(AdmissionClass::SpawnedSessionProgress).is_empty());
    }

    /// The registered set is pinned exactly, in both directions: the four
    /// classes the spec admits and no fifth, and — for a deployment that
    /// registers kinds — exactly those kinds in exactly those classes.
    ///
    /// [`AdmissionAllowlist::register`] is public API, so without this a
    /// fifth class or a quietly added kind would reach agents with no test
    /// objecting. The failure mode for this channel is not one bad event but
    /// a slow accumulation of individually defensible ones, which is only
    /// visible if the whole set is asserted rather than each addition.
    #[test]
    fn registration_admits_exactly_the_spec_classes_and_kinds() {
        assert_eq!(
            AdmissionClass::ALL.map(|class| class.as_str()),
            [
                "halting_and_stalls",
                "spawned_session_progress",
                "messages_addressed_to_this_agent",
                "duties_assigned_to_a_responsibility",
            ],
            "the spec admits exactly these four classes; a fifth is a spec change",
        );

        // M1 registers nothing, so the ground state is empty.
        assert_eq!(AdmissionAllowlist::new().len(), 0);

        // A deployment that arms every producer the spec enumerates ends up
        // with exactly these kinds, partitioned exactly. The set is built
        // from the production registrars themselves — not re-typed here — so
        // a registrar that starts admitting a second kind, or moves one
        // between classes, fails this assertion instead of passing it.
        let mut allowlist = AdmissionAllowlist::new();
        crate::agent_session_anti_halting::register_anti_halting_producer(&mut allowlist);
        crate::agent_session_safety_prompt::register_safety_prompt_producer(&mut allowlist);
        crate::agent_session_producers::register_m3_producers(&mut allowlist);
        crate::agent_session_producers::register_issue_confirmed_producer(&mut allowlist);
        crate::agent_session_workflow::register_workflow_milestone_producer(&mut allowlist);
        crate::agent_session_inbound::register_inbound_message_producers(&mut allowlist);
        crate::agent_session_duties::register_responsibility_duty_producers(&mut allowlist);

        let registered: Vec<(String, AdmissionClass)> = AdmissionClass::ALL
            .into_iter()
            .flat_map(|class| {
                allowlist.kinds_in(class).into_iter().map(move |k| (k.to_string(), class))
            })
            .collect();
        assert_eq!(
            registered,
            vec![
                // Class 1 — halting and stall detection: the hang ladder's
                // conclusion (M7), its periodic reminder while the command
                // stays stuck (M11, `[anti_halting.process_timeouts]`), and
                // the two behavioural detectors' conclusions — the agent
                // loop detector and the thinking-stall detector (M12).
                (
                    "loop.detected".to_string(),
                    AdmissionClass::HaltingAndStalls
                ),
                (
                    "process.timeout".to_string(),
                    AdmissionClass::HaltingAndStalls
                ),
                // M-S3's class-1 kind: a destructive-removal confirmation
                // Agent Harbor's acceptance gate refused to answer, so the
                // session sits awaiting input. The only one in this class the
                // substrate knows without diagnosing anything -- the gate's
                // own refusal is the detection.
                (
                    "safety.prompt.parked".to_string(),
                    AdmissionClass::HaltingAndStalls
                ),
                (
                    "stall.concluded".to_string(),
                    AdmissionClass::HaltingAndStalls
                ),
                (
                    "thinking.stall".to_string(),
                    AdmissionClass::HaltingAndStalls
                ),
                // Class 2 — progress from sessions this agent spawned.
                (
                    "issue.confirmed".to_string(),
                    AdmissionClass::SpawnedSessionProgress
                ),
                (
                    "session.finished".to_string(),
                    AdmissionClass::SpawnedSessionProgress
                ),
                (
                    "session.slow".to_string(),
                    AdmissionClass::SpawnedSessionProgress
                ),
                (
                    "workflow.milestone_landed".to_string(),
                    AdmissionClass::SpawnedSessionProgress
                ),
                // Class 3 — messages addressed to this agent (M7).
                (
                    "feedback.responded".to_string(),
                    AdmissionClass::MessagesAddressedToThisAgent
                ),
                (
                    "manager.corrected".to_string(),
                    AdmissionClass::MessagesAddressedToThisAgent
                ),
                (
                    "notification.responded".to_string(),
                    AdmissionClass::MessagesAddressedToThisAgent
                ),
                // ANC-AREQ7, 2026-12-08.
                (
                    "session.messaged".to_string(),
                    AdmissionClass::MessagesAddressedToThisAgent
                ),
                // Class 4 — duties assigned to a responsibility (proposed,
                // ANC-AREQ3).
                (
                    "alerts.digest".to_string(),
                    AdmissionClass::ResponsibilityDuties
                ),
            ],
            "the registered set changed: update the spec's enumerated kinds and this \
             assertion together, deliberately",
        );
        assert_eq!(allowlist.len(), 14);

        // Everything the spec explicitly refuses stays refused — `register`
        // admits a kind, never a neighbourhood of it.
        for rejected in ["session.commit", "session.progress", "heartbeat.report"] {
            assert!(
                !allowlist.is_admitted(&kind(rejected)),
                "{rejected} must not be admitted",
            );
        }
    }

    /// `issue.confirmed` resolves to **exactly one** class, and only because a
    /// registrar put it there: before
    /// [`register_issue_confirmed_producer`](crate::agent_session_producers::register_issue_confirmed_producer)
    /// runs it fails closed, and neighbouring kinds that are merely *spelled*
    /// like it keep failing closed afterwards.
    ///
    /// That distinction is the whole value of the allowlist. A channel whose
    /// admission is "does the string look like one of ours?" has no decision in
    /// it — the next publisher that invents `issue.noticed` is admitted by
    /// accident, and the slow accumulation of individually defensible kinds is
    /// the failure mode this list exists to make visible.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[test]
    fn test_issue_confirmed_is_registered_in_the_admitted_classes() {
        let confirmed = crate::agent_session_producers::issue_confirmed_kind();

        // The premise: nothing is admitted until a detector registers it.
        let empty = AdmissionAllowlist::new();
        assert_eq!(
            empty.admit(&confirmed),
            Err(AdmissionError::NotAdmitted {
                kind: confirmed.clone()
            }),
            "default-deny: the kind is not admitted by being spelled",
        );

        let mut allowlist = AdmissionAllowlist::new();
        crate::agent_session_producers::register_issue_confirmed_producer(&mut allowlist);

        // Exactly one class, and it is class 2 — progress from sessions this
        // agent spawned, which is where the spec puts it.
        assert_eq!(
            allowlist.admit(&confirmed),
            Ok(AdmissionClass::SpawnedSessionProgress)
        );
        assert_eq!(
            allowlist.len(),
            1,
            "the registrar admits one kind, not a family"
        );
        assert_eq!(
            allowlist.kinds_in(AdmissionClass::SpawnedSessionProgress),
            vec![confirmed.clone()]
        );
        for empty_class in [
            AdmissionClass::HaltingAndStalls,
            AdmissionClass::MessagesAddressedToThisAgent,
            AdmissionClass::ResponsibilityDuties,
        ] {
            assert!(
                allowlist.kinds_in(empty_class).is_empty(),
                "a kind lives in exactly one class: {empty_class}",
            );
        }

        // The neighbourhood stays closed. Each of these is a kind an agent or
        // a future publisher might reasonably reach for, and none has a
        // detector behind it.
        for neighbour in [
            "issue.filed",
            "issue.noticed",
            "issue.closed",
            "issue.confirmed.v2",
            "issue",
        ] {
            assert!(
                !allowlist.is_admitted(&kind(neighbour)),
                "{neighbour} must stay refused: admission follows a detector, not a spelling",
            );
        }
    }

    #[test]
    fn there_are_exactly_four_classes() {
        // The spec admits three approved classes and the proposed class 4
        // (ANC-AREQ3), and nothing else; a fifth is a spec change, so pin
        // the count and the numbering here.
        assert_eq!(AdmissionClass::ALL.len(), 4);
        assert_eq!(
            AdmissionClass::ALL.map(|class| class.number()),
            [1u8, 2, 3, 4]
        );
    }
}
