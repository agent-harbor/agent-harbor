// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prevented-halts metric — a derivation on the M0 generic processor.
//!
//! Implements the M1 deliverable of
//! `milestones/Session-Analytics.milestones.org` and the counting rule of
//! `specs/Prevented-Halts-Metric.md`. It is deliberately **not** a new
//! event type: it is a [`crate::processor::Derivation`] that
//!
//! 1. **selects** the qualifying objective events already recorded by the source
//!    subsystems (proxy credential rotation succeeded, proxy rate-limit absorbed,
//!    loop-driver dispatcher restart, anti-halting resume-confirmed, the
//!    existing `SessionResumed{deliverer=Manager}` lifecycle event, and the
//!    recorder's resumed overload-resume episode), and
//! 2. **dedups** each source by its natural per-episode identity (the "dedup
//!    key" column of the Prevented-Halts-Metric.md Counted-Events table), so one
//!    episode counts once no matter how many internal retries it took, and
//! 3. **counts** the deduped episodes as [`Metric::PreventedHalt`] counters
//!    keyed by **leaf** (M7 D1, PHM-AREQ2): the most specific cause the event
//!    tells apart, from the one table in [`leaf`].
//!
//! Two sources record their cause in a **refinement** that follows the
//! counted event (M7 D2), because the counted events shipped without it and
//! keep their wire layout: `ProxyRateLimitAbsorbedReason` says whether an
//! absorbed hold was a rate limit or an overload, and `SessionResumedKind`
//! whether a Manager continuation answered a blocked question or followed a
//! turn end. A refinement is never an episode of its own: it moves the episode
//! it refines (matched by that episode's dedup key, in either order) into its
//! leaf, and an episode that never gets one stays in the leaf its event proves
//! (`proxy.rate_limit`, `manager.continue`). [`Sighting`] tells a sink which
//! happened.
//!
//! Registered on the processor exactly like any other metric — no processor
//! change — via [`crate::processor::MetricProcessor::register`]. The seam is the
//! one M0 proved with `extra_derivation_registers_without_touching_processor`.
//!
//! What does **not** count (per the spec):
//! - a controlled `# Stop` halt — the loop driver stops instead of recording a
//!   `DispatcherRestarted`, so there is no event to select;
//! - a routine Manager instruction the agent was **not** blocked on — that is a
//!   `SessionResumed` with a non-`Manager` deliverer (or no preceding
//!   `SessionAwaitingInput`); this derivation only counts a `SessionResumed`
//!   whose deliverer is `Manager`.

use crate::processor::{Derivation, SessionContext};
use crate::store::{AnalyticsStore, Metric, Scope};
use ah_rest_api_contract::{
    AwaitingInputKind, OVERLOAD_RESUME_STATE_CLOSED, OVERLOAD_RESUME_STATE_WAKE, ProxyHoldReason,
    SessionDeliverer, SessionEvent, SessionPreventedHaltLeafCount,
};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// The source of a counted episode: one row of the
/// `specs/Prevented-Halts-Metric.md` § "Counted Events" table, and the
/// **namespace of its dedup key**.
///
/// These were the store counter's `kind=` dimension until M7 D1 keyed the
/// counter by [`leaf`]. They stay because the dedup rule is defined per source
/// (each row has its own dedup key), and keeping the namespace exactly as it
/// was keeps the dedup exactly as it was: a safety prompt and a diagnosed
/// stall share one row's key space (`(session_id, intervention_id)`) even
/// though they land in different leaves.
pub mod source {
    /// Credential rotation succeeded (proxy).
    pub const PROXY_ROTATION: &str = "proxy_rotation";
    /// Rate-limit / capacity throttle absorbed (proxy).
    pub const PROXY_RATE_LIMIT: &str = "proxy_rate_limit";
    /// Dispatcher restarted (long-horizon loop driver outer restart).
    pub const DISPATCHER_RESTART: &str = "dispatcher_restart";
    /// Session continued by the Manager (`SessionResumed{deliverer=Manager}`).
    pub const MANAGER_RESUME: &str = "manager_resume";
    /// Anti-halting intervention resumed forward progress (resume-confirmed),
    /// and the safety prompt accepted behind the gate, which is the same
    /// `AntiHaltingResumeConfirmed` event with
    /// [`super::leaf::SAFETY_PROMPT_STALL_TYPE`] as its `stall_type`
    /// (`specs/Agent-Safety-Prompts.md`, `specs/Prevented-Halts-Metric.md`
    /// § "Counted Events").
    pub const ANTI_HALTING: &str = "anti_halting";
    /// A session a provider overload stopped, resumed by its recorder: an
    /// overload-resume episode that closed `llm_traffic_succeeded` after
    /// Agent Harbor typed its resume prompt (HD-AREQ6,
    /// `specs/Halt-Discovery.md` § "Resuming after an overload the proxy
    /// could not absorb").
    pub const OVERLOAD_RESUME: &str = "overload_resume";
}

/// The prevented-halts **leaves**: the one table of each leaf's key,
/// user-facing name and group (`specs/Prevented-Halts-Metric.md` § "Leaf
/// counters and their names", PHM-AREQ2).
///
/// Every surface that shows a leaf — the TUI, the WebUI (over the API), the
/// analytics views and the developer tool — reads its name from here; nothing
/// else spells one. The keys, names and their order are copied from the spec
/// table, and `leaf_names_come_from_one_table`
/// (`crates/ah-analytics/tests/prevented_halt_leaves.rs`) parses the spec and
/// fails when the two differ. A new leaf is added to the spec table first,
/// with its name, in the same change that makes the derivation count it.
pub mod leaf {
    /// One leaf: the most specific cause of a prevented halt that a recorded
    /// event can tell apart.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct Leaf {
        /// The stable key, `<source>.<cause>` (e.g. `stall.deadlock`). It is the
        /// store counter's `leaf=` dimension and the OpenTelemetry
        /// `ah.prevented_halts.leaf` attribute.
        pub key: &'static str,
        /// The one user-facing name (e.g. `Command deadlocked`).
        pub name: &'static str,
        /// The `<source>` part of the key: the [`LeafGroup`] the leaf belongs to,
        /// when that source has a group (see [`group_of`]).
        pub group: &'static str,
    }

    /// A group of very strongly related leaves: the leaves of one source.
    ///
    /// A surface heads a source's leaves with the group's name only when two or
    /// more of that source's leaves are non-zero (§ "Leaf counters and their
    /// names", rule "Groups"). The `safety` source has a single leaf, so it has
    /// no group and is never headed.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct LeafGroup {
        /// The source part of the member leaves' keys (e.g. `stall`).
        pub key: &'static str,
        /// The group's user-facing name (e.g. `Stuck commands`).
        pub name: &'static str,
        /// One line shown under the group saying what Agent Harbor did, when
        /// the spec gives the group one.
        pub note: Option<&'static str>,
    }

    /// Group key of the LLM API proxy's leaves.
    pub const GROUP_PROXY: &str = "proxy";
    /// Group key of the long-horizon loop driver's leaves.
    pub const GROUP_LOOP: &str = "loop";
    /// Group key of the Manager's leaves.
    pub const GROUP_MANAGER: &str = "manager";
    /// Group key of the anti-halting subsystem's diagnosed stalls.
    pub const GROUP_STALL: &str = "stall";
    /// Source key of the safety-prompt gate (a single leaf, no group).
    pub const SOURCE_SAFETY: &str = "safety";

    /// Rate-limit absorbed, for a 429 or a provider's rate-limit answer.
    pub const PROXY_RATE_LIMIT: &str = "proxy.rate_limit";
    /// Rate-limit absorbed, for a capacity or overload answer.
    pub const PROXY_OVERLOAD: &str = "proxy.overload";
    /// Credential rotation succeeded after a usage limit: the rotation's
    /// `trigger_status` is `429` (PHM-AREQ3).
    pub const PROXY_ROTATION_LIMIT: &str = "proxy.rotation_limit";
    /// Credential rotation succeeded after a sign-in failure: `trigger_status`
    /// `401` or `403` (PHM-AREQ3; see [`rotation_leaf_key`] for a status the
    /// proxy never records).
    pub const PROXY_ROTATION_AUTH: &str = "proxy.rotation_auth";
    /// The `trigger_status` of a rotation the proxy made because the account
    /// hit a usage limit. The proxy's fault classifier recognises a usage limit
    /// only in this status (`ah_credentials::classify_upstream_fault`), and
    /// switches on a refused credential (`401`, `403`) otherwise.
    pub const USAGE_LIMIT_STATUS: u16 = 429;

    /// The leaf of a credential rotation triggered by `trigger_status`
    /// (`specs/Prevented-Halts-Metric.md` § "Leaf counters and their names",
    /// rule "A rotation's leaf is decided by the status that triggered it").
    pub fn rotation_leaf_key(trigger_status: u16) -> &'static str {
        match trigger_status {
            USAGE_LIMIT_STATUS => PROXY_ROTATION_LIMIT,
            401 | 403 => PROXY_ROTATION_AUTH,
            // No producer records another status: the proxy rotates only on
            // the three above. A rotation recorded with one still counts once,
            // as "not a usage limit"; a producer that rotates on a new status
            // gets a leaf named in the spec first.
            _ => PROXY_ROTATION_AUTH,
        }
    }
    /// The overload resume of Halt-Discovery HD-AREQ6: an overload-resume
    /// episode the recorder resumed ([`super::source::OVERLOAD_RESUME`]).
    pub const PROXY_OVERLOAD_RESUME: &str = "proxy.overload_resume";
    /// Dispatcher restarted.
    pub const LOOP_DISPATCHER_RESTART: &str = "loop.dispatcher_restart";
    /// The Manager answered a question the session was blocked on.
    pub const MANAGER_ANSWER: &str = "manager.answer";
    /// The Manager continued the session after the agent ended its turn.
    pub const MANAGER_CONTINUE: &str = "manager.continue";
    /// `stall_type = interactive`.
    pub const STALL_INTERACTIVE: &str = "stall.interactive";
    /// `stall_type = deadlock`.
    pub const STALL_DEADLOCK: &str = "stall.deadlock";
    /// `stall_type = network`.
    pub const STALL_NETWORK: &str = "stall.network";
    /// `stall_type = waiting_for_event`.
    pub const STALL_WAITING_FOR_EVENT: &str = "stall.waiting_for_event";
    /// `stall_type = file_io`.
    pub const STALL_FILE_IO: &str = "stall.file_io";
    /// `stall_type = resource_wait`.
    pub const STALL_RESOURCE_WAIT: &str = "stall.resource_wait";
    /// `stall_type = busy_loop`.
    pub const STALL_BUSY_LOOP: &str = "stall.busy_loop";
    /// `stall_type = unknown`, or a stall type this table does not name.
    pub const STALL_UNKNOWN: &str = "stall.unknown";
    /// A safety prompt accepted behind the gate.
    pub const SAFETY_PROMPT: &str = "safety.prompt";

    /// The `stall_type` the safety-prompt gate records on its
    /// `AntiHaltingResumeConfirmed` (`specs/Agent-Safety-Prompts.md`). The
    /// recorder's question pipe (`crates/ah-tui/src/native_tui_question_pipe.rs`)
    /// writes it from this constant, so the producer and this classifier
    /// cannot disagree.
    pub const SAFETY_PROMPT_STALL_TYPE: &str = "safety_prompt";

    /// The line under "Stuck commands" saying what Agent Harbor did (§ "Leaf
    /// counters and their names", rule "Groups").
    pub const STUCK_COMMANDS_NOTE: &str =
        "Agent Harbor told the agent what the command was stuck on, and the agent got going again.";

    /// The store counter dimension that carries the leaf key
    /// (`leaf=<key>` on [`crate::Metric::PreventedHalt`]).
    pub const DIMENSION: &str = "leaf";

    /// Every leaf, in the spec table's order — the order a surface lists them.
    pub const LEAVES: &[Leaf] = &[
        leaf(PROXY_RATE_LIMIT, "Rate limit waited out", GROUP_PROXY),
        leaf(PROXY_OVERLOAD, "Provider overload waited out", GROUP_PROXY),
        leaf(
            PROXY_ROTATION_LIMIT,
            "Switched accounts after a usage limit",
            GROUP_PROXY,
        ),
        leaf(
            PROXY_ROTATION_AUTH,
            "Switched accounts after a sign-in failure",
            GROUP_PROXY,
        ),
        leaf(
            PROXY_OVERLOAD_RESUME,
            "Resumed after a provider outage",
            GROUP_PROXY,
        ),
        leaf(LOOP_DISPATCHER_RESTART, "Work loop restarted", GROUP_LOOP),
        leaf(
            MANAGER_ANSWER,
            "Question answered by the Manager",
            GROUP_MANAGER,
        ),
        leaf(MANAGER_CONTINUE, "Continued by the Manager", GROUP_MANAGER),
        leaf(STALL_INTERACTIVE, "Command stuck on a prompt", GROUP_STALL),
        leaf(STALL_DEADLOCK, "Command deadlocked", GROUP_STALL),
        leaf(STALL_NETWORK, "Command stuck on the network", GROUP_STALL),
        leaf(
            STALL_WAITING_FOR_EVENT,
            "Command waiting for an event that never came",
            GROUP_STALL,
        ),
        leaf(STALL_FILE_IO, "Command stuck on disk I/O", GROUP_STALL),
        leaf(
            STALL_RESOURCE_WAIT,
            "Command waiting on a resource",
            GROUP_STALL,
        ),
        leaf(STALL_BUSY_LOOP, "Command spinning in a loop", GROUP_STALL),
        leaf(
            STALL_UNKNOWN,
            "Command stalled (cause unknown)",
            GROUP_STALL,
        ),
        leaf(SAFETY_PROMPT, "Safety prompt answered", SOURCE_SAFETY),
    ];

    /// The groups, in the spec's order.
    pub const GROUPS: &[LeafGroup] = &[
        LeafGroup {
            key: GROUP_PROXY,
            name: "LLM provider",
            note: None,
        },
        LeafGroup {
            key: GROUP_LOOP,
            name: "Work loop",
            note: None,
        },
        LeafGroup {
            key: GROUP_MANAGER,
            name: "Manager",
            note: None,
        },
        LeafGroup {
            key: GROUP_STALL,
            name: "Stuck commands",
            note: Some(STUCK_COMMANDS_NOTE),
        },
    ];

    const fn leaf(key: &'static str, name: &'static str, group: &'static str) -> Leaf {
        Leaf { key, name, group }
    }

    /// The leaf with `key`, or `None` for a key the table does not hold.
    pub fn find(key: &str) -> Option<&'static Leaf> {
        LEAVES.iter().find(|l| l.key == key)
    }

    /// The user-facing name of the leaf with `key`.
    pub fn name_of(key: &str) -> Option<&'static str> {
        find(key).map(|l| l.name)
    }

    /// The group the leaf with `key` belongs to; `None` for an unknown key and
    /// for a leaf whose source has no group (`safety.prompt`).
    pub fn group_of(key: &str) -> Option<&'static LeafGroup> {
        let leaf = find(key)?;
        GROUPS.iter().find(|g| g.key == leaf.group)
    }

    /// The position of the leaf with `key` in [`LEAVES`] — the order a surface
    /// lists leaves in.
    pub fn order_of(key: &str) -> Option<usize> {
        LEAVES.iter().position(|l| l.key == key)
    }

    /// The store counter bucket of the leaf with `key`: `leaf=<key>`.
    pub fn counter_bucket(key: &str) -> String {
        format!("{DIMENSION}={key}")
    }

    /// The leaf of an `AntiHaltingResumeConfirmed` with `stall_type`.
    ///
    /// The safety prompt's `stall_type` is `safety.prompt`; a diagnosed stall
    /// is `stall.<stall_type>` (the anti-halting subsystem's `stall_type_for`
    /// values, which the `stall.*` keys copy); any other value — one recorded
    /// by a newer producer, or a free-form label — is `stall.unknown`, as the
    /// table says, so the episode still counts in exactly one leaf.
    pub fn for_stall_type(stall_type: &str) -> &'static Leaf {
        if stall_type == SAFETY_PROMPT_STALL_TYPE {
            return by_key(SAFETY_PROMPT);
        }
        LEAVES
            .iter()
            .filter(|l| l.group == GROUP_STALL)
            .find(|l| l.key.strip_prefix("stall.") == Some(stall_type))
            .unwrap_or_else(|| by_key(STALL_UNKNOWN))
    }

    /// A leaf this module itself names. The keys passed are the constants
    /// above, all of which are rows of [`LEAVES`] (asserted by this module's
    /// tests), so the lookup cannot miss; should the table ever lose one, the
    /// first leaf is returned rather than panicking in a counting path.
    pub(crate) fn by_key(key: &str) -> &'static Leaf {
        find(key).unwrap_or(&LEAVES[0])
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn every_named_constant_is_a_row_and_keys_are_unique() {
            for key in [
                PROXY_RATE_LIMIT,
                PROXY_OVERLOAD,
                PROXY_ROTATION_LIMIT,
                PROXY_ROTATION_AUTH,
                PROXY_OVERLOAD_RESUME,
                LOOP_DISPATCHER_RESTART,
                MANAGER_ANSWER,
                MANAGER_CONTINUE,
                STALL_INTERACTIVE,
                STALL_DEADLOCK,
                STALL_NETWORK,
                STALL_WAITING_FOR_EVENT,
                STALL_FILE_IO,
                STALL_RESOURCE_WAIT,
                STALL_BUSY_LOOP,
                STALL_UNKNOWN,
                SAFETY_PROMPT,
            ] {
                assert_eq!(by_key(key).key, key);
            }
            let mut keys: Vec<_> = LEAVES.iter().map(|l| l.key).collect();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), LEAVES.len(), "leaf keys are unique");
        }

        #[test]
        fn lookups_read_the_table() {
            assert_eq!(name_of(STALL_DEADLOCK), Some("Command deadlocked"));
            assert_eq!(name_of("stall.nope"), None);
            assert_eq!(
                group_of(STALL_DEADLOCK).map(|g| g.name),
                Some("Stuck commands")
            );
            assert_eq!(group_of(SAFETY_PROMPT), None);
            assert_eq!(order_of(PROXY_RATE_LIMIT), Some(0));
            assert_eq!(order_of(SAFETY_PROMPT), Some(LEAVES.len() - 1));
            assert_eq!(
                counter_bucket(PROXY_ROTATION_LIMIT),
                "leaf=proxy.rotation_limit"
            );
            assert_eq!(rotation_leaf_key(429), PROXY_ROTATION_LIMIT);
            assert_eq!(rotation_leaf_key(401), PROXY_ROTATION_AUTH);
            assert_eq!(rotation_leaf_key(403), PROXY_ROTATION_AUTH);
        }
    }
}

/// One prevented-halt episode as [`PreventedHaltsDerivation::episode_of`]
/// selects it from a recorded event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    /// The leaf it is counted in — exactly one.
    pub leaf: &'static leaf::Leaf,
    /// The Counted-Events row it was selected by ([`source`]), which is also
    /// the namespace of [`Self::dedup_key`].
    pub source: &'static str,
    /// The episode's identity within the session and source (the "dedup key"
    /// column of the Counted-Events table, without the session id, which
    /// [`PreventedHaltsDerivation::first_sighting`] adds).
    pub dedup_key: String,
}

/// A refinement of a counted episode, as
/// [`PreventedHaltsDerivation::refinement_of`] reads it from a recorded event:
/// the episode it refines (its source row and dedup key) and the leaf the
/// refinement puts it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refinement {
    /// The Counted-Events row of the refined episode ([`source`]).
    pub source: &'static str,
    /// The refined episode's dedup key within the session and source.
    pub dedup_key: String,
    /// The leaf the refined episode belongs in.
    pub leaf: &'static leaf::Leaf,
}

/// What one recorded event did to the episodes a
/// [`PreventedHaltsDerivation`] has counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sighting {
    /// A new episode, counted once in `leaf`.
    Counted {
        /// The leaf it is counted in.
        leaf: &'static leaf::Leaf,
        /// `true` while a refinement may still move it to another leaf: its
        /// source records its cause in a refinement and none has been read
        /// for it yet. A sink that cannot take a count back (the monotonic
        /// OpenTelemetry counter) waits for it; one that can (the store)
        /// counts at once and moves the count on [`Sighting::Moved`].
        refinable: bool,
        /// The episode's identity in this derivation, which a later
        /// [`Sighting::Moved`] names.
        episode_key: String,
    },
    /// A refinement moved an episode counted earlier from one leaf to
    /// another. The count is unchanged: still one episode.
    Moved {
        /// The leaf it was counted in.
        from: &'static leaf::Leaf,
        /// The leaf it now belongs in.
        to: &'static leaf::Leaf,
        /// The episode's identity, as its [`Sighting::Counted`] named it.
        episode_key: String,
    },
}

/// The fold state of a [`PreventedHaltsDerivation`].
#[derive(Default)]
struct FoldState {
    /// Every counted episode, `"source\u{1f}session\u{1f}k1\u{1f}k2…"`, and
    /// the leaf it is counted in now. An episode is counted only the first
    /// time its key is seen.
    counted: HashMap<String, CountedEpisode>,
    /// Refinements read before the episode they refine (same key format): the
    /// leaf to count that episode in when it arrives.
    early_refinements: HashMap<String, &'static leaf::Leaf>,
    /// Per session, the overload-resume episodes whose prompt was typed (a
    /// `wake` with `prompted`) and that have not closed yet: the resumed
    /// turns. An episode counts only when it closes from here, and the
    /// session's absorbed overloads fold into it meanwhile.
    resumed_turns: HashMap<String, HashSet<String>>,
}

/// One counted episode in [`FoldState::counted`].
struct CountedEpisode {
    /// The leaf it is counted in now.
    leaf: &'static leaf::Leaf,
    /// Whether a refinement has decided its leaf (so another cannot move it).
    refined: bool,
}

/// The prevented-halts counting derivation.
///
/// Holds the per-source dedup state so repeated/retried records of one episode
/// fold into a single count, and the leaf each counted episode is in, so a
/// refinement can move it. The state is interior-mutable ([`Mutex`]) because
/// [`Derivation::observe`] takes `&self` (the processor replays the same
/// registered derivations across a session's events). One
/// `PreventedHaltsDerivation` instance is scoped to one processor run; construct
/// a fresh one per session-tier replay.
#[derive(Default)]
pub struct PreventedHaltsDerivation {
    state: Mutex<FoldState>,
}

/// The overload-resume episode `event` closes as a prevented halt
/// ([`source::OVERLOAD_RESUME`], counted in [`leaf::PROXY_OVERLOAD_RESUME`]),
/// keyed by its episode id, or what it does to `resumed_turns` (the
/// session's open resumed turns): a prompted wake opens one, a close ends
/// one.
fn overload_resume_episode(
    resumed_turns: &mut HashSet<String>,
    event: &ah_rest_api_contract::SessionOverloadResumeEvent,
) -> Option<Episode> {
    let episode = String::from_utf8_lossy(&event.episode_id).into_owned();
    if event.state == OVERLOAD_RESUME_STATE_WAKE.as_bytes() {
        if event.prompted {
            resumed_turns.insert(episode);
        }
        return None;
    }
    if event.state != OVERLOAD_RESUME_STATE_CLOSED.as_bytes() {
        return None;
    }
    let resumed = resumed_turns.remove(&episode);
    (resumed && event.reason == b"llm_traffic_succeeded").then(|| resumed_overload_episode(event))
}

/// The prevented-halt episode of an overload-resume close that
/// [`overload_resume_episode`] counts: its leaf, source row and identity.
fn resumed_overload_episode(event: &ah_rest_api_contract::SessionOverloadResumeEvent) -> Episode {
    Episode {
        leaf: leaf::by_key(leaf::PROXY_OVERLOAD_RESUME),
        source: source::OVERLOAD_RESUME,
        dedup_key: String::from_utf8_lossy(&event.episode_id).into_owned(),
    }
}

impl PreventedHaltsDerivation {
    /// Construct a fresh derivation with an empty dedup set.
    pub fn new() -> Self {
        Self::default()
    }

    /// The leaf `event` would be counted in, if it is a prevented halt at all
    /// (without consulting or updating any dedup state).
    pub fn leaf_of(event: &SessionEvent) -> Option<&'static leaf::Leaf> {
        Self::episode_of(event).map(|episode| episode.leaf)
    }

    /// The prevented-halt episode `event` reports, if it is one: its leaf, its
    /// source row and its identity within the session.
    ///
    /// What does **not** count returns `None`: a non-Manager resume (a human
    /// answered a real halt, or a system continuation that is the
    /// `dispatcher_restart` row when it applies), a refinement
    /// ([`Self::refinement_of`]), and every other event — including the
    /// derived `PreventedHalts` publication, so the published level can never
    /// be recounted. The leaf is the one the event alone proves; a refinement
    /// may move the episode later.
    pub fn episode_of(event: &SessionEvent) -> Option<Episode> {
        let (leaf_key, source_row, dedup_key) = match event {
            // Credential rotation succeeded — dedup
            // `(session_id, upstream_request_id, account_rotated_to)`. The
            // status that triggered it picks the leaf: a usage limit or a
            // sign-in failure (PHM-AREQ3). Every recorded rotation carries it.
            SessionEvent::ProxyCredentialRotated(e) => (
                leaf::rotation_leaf_key(e.trigger_status),
                source::PROXY_ROTATION,
                format!(
                    "{}\u{1f}{}",
                    String::from_utf8_lossy(&e.upstream_request_id),
                    String::from_utf8_lossy(&e.account_rotated_to),
                ),
            ),
            // Rate-limit absorbed — dedup `(session_id, upstream_request_id)`;
            // every retry of one request records the same id and folds into one.
            //
            // Leaf: `proxy.rate_limit` until its refinement says otherwise.
            // The event itself (`upstream_request_id`, `attempts`,
            // `cumulative_wait_ms`) does not record whether the held answer
            // was a rate limit or an overload; the proxy records that in the
            // `ProxyRateLimitAbsorbedReason` that follows it (M7 D2,
            // [`Self::refinement_of`]). A hold without one — recorded before
            // the reason existed — counts as `proxy.rate_limit`, the leaf the
            // event proves (the spec's recording-gap rule).
            SessionEvent::ProxyRateLimitAbsorbed(e) => (
                leaf::PROXY_RATE_LIMIT,
                source::PROXY_RATE_LIMIT,
                String::from_utf8_lossy(&e.upstream_request_id).to_string(),
            ),
            // Dispatcher restarted — dedup `(session_id, campaign_id, restart_seq)`.
            SessionEvent::DispatcherRestarted(e) => (
                leaf::LOOP_DISPATCHER_RESTART,
                source::DISPATCHER_RESTART,
                format!(
                    "{}\u{1f}{}",
                    String::from_utf8_lossy(&e.campaign_id),
                    e.restart_seq,
                ),
            ),
            // Anti-halting intervention resumed progress — dedup
            // `(session_id, intervention_id)`; one count per stall incident.
            // The leaf is the recorded `stall_type`'s (`leaf::for_stall_type`):
            // a diagnosed stall category, the accepted safety prompt, or
            // `stall.unknown` for a type the table does not name. The dedup
            // namespace stays the one anti-halting source, as before the
            // split, so the count is unchanged.
            SessionEvent::AntiHaltingResumeConfirmed(e) => {
                let stall_type = String::from_utf8_lossy(&e.stall_type);
                return Some(Episode {
                    leaf: leaf::for_stall_type(&stall_type),
                    source: source::ANTI_HALTING,
                    dedup_key: String::from_utf8_lossy(&e.intervention_id).to_string(),
                });
            }
            // Session continued by the Manager — the existing lifecycle event
            // with `deliverer = Manager`. This covers BOTH forms the metric
            // counts (`specs/Prevented-Halts-Metric.md`): answering a
            // blocked question AND a turn-end continue/steer of a session that
            // ended its turn awaiting direction (MDM M4). The turn-end steer is
            // recorded as a `SessionResumed{deliverer=Manager}` even when the
            // process was still live (MDM M4 emits it on the live push path), so
            // it flows through here identically to a dormant-resume answer.
            //
            // Leaf: `manager.continue` until its refinement says otherwise.
            // `SessionResumedEvent` records the deliverer, the participant,
            // the account and the time — not whether the Manager answered a
            // question or followed a turn end. The delivery records that in
            // the `SessionResumedKind` that follows it (M7 D2,
            // [`Self::refinement_of`]). A preceding `SessionAwaitingInputKind`
            // cannot stand in for it: the live push path emits the Manager's
            // `SessionResumed` with no park before it, and a park's kind is
            // the agent's state, not what the Manager's message did. A resume
            // without a kind proves that the Manager continued the session,
            // which is exactly the `manager.continue` name ("Continued by the
            // Manager"), so it counts there (the spec's recording-gap rule).
            //
            // A non-Manager deliverer (human/system) is NOT a prevented halt: a
            // human-answered question is a real halt that required user action,
            // and a system/loop-driver continuation is the `dispatcher_restart`
            // row when applicable.
            //
            // Dedup `(session_id, resume_seq)`: `resume_seq` is the resume
            // event's own timestamp — a per-episode identity that is *stable*
            // (a redundant re-record of the same continuation carries the same
            // timestamp and folds to one count) yet *distinct* per continuation
            // (each Manager continuation is emitted at a distinct instant). This
            // is stable under replay, unlike a running count of prior resumes.
            SessionEvent::SessionResumed(e) if e.deliverer == SessionDeliverer::Manager => (
                leaf::MANAGER_CONTINUE,
                source::MANAGER_RESUME,
                e.timestamp.to_string(),
            ),
            _ => return None,
        };
        Some(Episode {
            leaf: leaf::by_key(leaf_key),
            source: source_row,
            dedup_key,
        })
    }

    /// Whether the derivation reads `event` at all: a counted source event, a
    /// refinement of one, or an overload-resume record (whose closed episode
    /// may count). A host that forwards only some events to the fold it hosts
    /// forwards at least these, or its count misses episodes.
    pub fn reads(event: &SessionEvent) -> bool {
        Self::episode_of(event).is_some()
            || Self::refinement_of(event).is_some()
            || matches!(event, SessionEvent::OverloadResume(_))
    }

    /// The refinement `event` records, if it is one: which counted episode it
    /// refines and the leaf it puts that episode in (M7 D2).
    ///
    /// - `ProxyRateLimitAbsorbedReason` refines the absorbed hold of the same
    ///   `upstream_request_id`: a rate limit is `proxy.rate_limit`, an
    ///   overload `proxy.overload`.
    /// - `SessionResumedKind` refines the `SessionResumed` of the same
    ///   `timestamp` (the Manager-resume dedup key): a delivery that ended a
    ///   pending question is `manager.answer`, one that followed a turn end
    ///   `manager.continue`. An `Unknown` kind decides nothing, and the kind of
    ///   a resume that is no Manager continuation refines nothing, because no
    ///   such episode is ever counted.
    pub fn refinement_of(event: &SessionEvent) -> Option<Refinement> {
        let (source_row, dedup_key, leaf_key) = match event {
            SessionEvent::ProxyRateLimitAbsorbedReason(e) => (
                source::PROXY_RATE_LIMIT,
                String::from_utf8_lossy(&e.upstream_request_id).to_string(),
                match e.reason {
                    ProxyHoldReason::RateLimit => leaf::PROXY_RATE_LIMIT,
                    ProxyHoldReason::Overload => leaf::PROXY_OVERLOAD,
                },
            ),
            SessionEvent::SessionResumedKind(e) => (
                source::MANAGER_RESUME,
                e.timestamp.to_string(),
                match e.kind {
                    AwaitingInputKind::QuestionPending => leaf::MANAGER_ANSWER,
                    AwaitingInputKind::TurnEnded => leaf::MANAGER_CONTINUE,
                    // A resume after credential rotation is not a Manager's
                    // answer or continue.
                    AwaitingInputKind::Unknown | AwaitingInputKind::LoginExpired => return None,
                },
            ),
            _ => return None,
        };
        Some(Refinement {
            source: source_row,
            dedup_key,
            leaf: leaf::by_key(leaf_key),
        })
    }

    /// Whether episodes of `source_row` record their cause in a refinement
    /// ([`Self::refinement_of`]).
    fn is_refinable_source(source_row: &str) -> bool {
        source_row == source::PROXY_RATE_LIMIT || source_row == source::MANAGER_RESUME
    }

    /// The episode identity this derivation keys its state by: the source
    /// namespaces the key, exactly as the per-source `kind` did before the
    /// leaves (so the dedup is unchanged), and the session id is part of every
    /// dedup key (the spec keys are all `(session_id, …)`), so cross-session
    /// episodes never collide.
    fn episode_key(ctx: &SessionContext, source_row: &str, dedup_key: &str) -> String {
        format!("{source_row}\u{1f}{}\u{1f}{dedup_key}", ctx.session_id)
    }

    /// Fold one recorded event: a new episode is [`Sighting::Counted`], a
    /// refinement of a counted episode that changes its leaf is
    /// [`Sighting::Moved`], and everything else — a retried record of a
    /// counted episode, a refinement that changes nothing or arrives before
    /// its episode (it is kept for that episode), an event that is no
    /// prevented halt — is `None`.
    ///
    /// This is the one counting rule: [`Derivation::observe`] writes the
    /// `PreventedHalt` store counter from it, the OpenTelemetry bridge
    /// (`PreventedHaltsExporter`, feature `otel`) the `ah.prevented_halts.count`
    /// counter, and [`SessionPreventedHalts`] the published count, so all of
    /// them count exactly the same episodes in the same leaves.
    ///
    /// Two sources need the session's history, which is why this and not
    /// [`Self::episode_of`] is the rule. A resumed overload
    /// ([`source::OVERLOAD_RESUME`], leaf [`leaf::PROXY_OVERLOAD_RESUME`]) is
    /// an `OverloadResume` episode that closed `llm_traffic_succeeded` after a
    /// `wake` that had the recorder type its prompt; and while such a resumed
    /// turn is open, the session's `ProxyRateLimitAbsorbed` is that turn's own
    /// answer, folded into the episode rather than counted again
    /// (`specs/Prevented-Halts-Metric.md` § "Counted Events").
    pub fn sight(&self, ctx: &SessionContext, event: &SessionEvent) -> Option<Sighting> {
        let mut state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(refinement) = Self::refinement_of(event) {
            let key = Self::episode_key(ctx, refinement.source, &refinement.dedup_key);
            let Some(counted) = state.counted.get_mut(&key) else {
                // Read before its episode: count that episode in this leaf
                // when it arrives. The first refinement read decides.
                state.early_refinements.entry(key).or_insert(refinement.leaf);
                return None;
            };
            if counted.refined {
                return None;
            }
            counted.refined = true;
            let from = counted.leaf;
            if from == refinement.leaf {
                return None;
            }
            counted.leaf = refinement.leaf;
            return Some(Sighting::Moved {
                from,
                to: refinement.leaf,
                episode_key: key,
            });
        }
        let episode = match event {
            SessionEvent::OverloadResume(resume) => overload_resume_episode(
                state.resumed_turns.entry(ctx.session_id.clone()).or_default(),
                resume,
            )?,
            SessionEvent::ProxyRateLimitAbsorbed(_)
                if state
                    .resumed_turns
                    .get(&ctx.session_id)
                    .is_some_and(|turns| !turns.is_empty()) =>
            {
                return None;
            }
            _ => Self::episode_of(event)?,
        };
        let key = Self::episode_key(ctx, episode.source, &episode.dedup_key);
        if state.counted.contains_key(&key) {
            return None;
        }
        let early = state.early_refinements.remove(&key);
        let leaf = early.unwrap_or(episode.leaf);
        let refinable = early.is_none() && Self::is_refinable_source(episode.source);
        state.counted.insert(
            key.clone(),
            CountedEpisode {
                leaf,
                refined: early.is_some(),
            },
        );
        Some(Sighting::Counted {
            leaf,
            refinable,
            episode_key: key,
        })
    }

    /// The leaf of the episode `event` reports when this is the **first**
    /// sighting of its dedup key in this derivation's lifetime; `None` for a
    /// repeated or retried record of an episode already seen, for a
    /// refinement, and for an event that is no prevented halt. The leaf is the
    /// one the episode is counted in at that moment ([`Self::sight`] says
    /// whether a refinement may still move it).
    pub fn first_sighting(
        &self,
        ctx: &SessionContext,
        event: &SessionEvent,
    ) -> Option<&'static leaf::Leaf> {
        match self.sight(ctx, event)? {
            Sighting::Counted { leaf, .. } => Some(leaf),
            Sighting::Moved { .. } => None,
        }
    }
}

impl Derivation for PreventedHaltsDerivation {
    fn name(&self) -> &'static str {
        "prevented_halts"
    }

    fn observe(&self, ctx: &SessionContext, event: &SessionEvent, store: &mut AnalyticsStore) {
        match self.sight(ctx, event) {
            Some(Sighting::Counted { leaf, .. }) => store.add_counter(
                Scope::Session(ctx.session_id.clone()),
                Metric::PreventedHalt,
                leaf::counter_bucket(leaf.key),
                1,
            ),
            Some(Sighting::Moved { from, to, .. }) => store.move_counter(
                Scope::Session(ctx.session_id.clone()),
                Metric::PreventedHalt,
                &leaf::counter_bucket(from.key),
                leaf::counter_bucket(to.key),
                1,
            ),
            None => {}
        }
    }
}

/// One session's **live** prevented-halts count, and the publication of it —
/// the single computation PHM-AREQ1 (`specs/Prevented-Halts-Metric.md`)
/// requires, running where the session lives.
///
/// This is the component the Agent Harbor daemon and any other process that
/// hosts a session fold a session's events through: it owns no selection or
/// dedup rule of its own but defers to [`PreventedHaltsDerivation`], so the
/// store counter, the OpenTelemetry counter and every surface count exactly
/// the same episodes. It keeps no global state — one instance per session
/// stream, constructed by its host — so it is usable as a library component
/// (an embedding front-end can fold a session it hosts itself).
///
/// # Publication
///
/// The level is published as the derived [`SessionEvent::PreventedHalts`]
/// event, which rides the session channel each surface already consumes: the
/// non-zero leaves the episodes are counted in, in the order of the leaf table
/// ([`leaf::LEAVES`]), and their sum as the count
/// (`specs/Prevented-Halts-Metric.md` § "Publication of the leaves").
/// [`Self::publish_after`] is the one production publisher: a host pipes each
/// of the session's events through it and forwards the publication it
/// returns, which is `Some` exactly when the level changed — a new episode, or
/// a refinement that moved an episode counted earlier to another leaf (the
/// count is then unchanged). Because the publication is a level and not an
/// increment, a surface that joins late, reconnects, or sees it twice still
/// shows the right numbers, and a host may also publish the current level
/// unprompted with [`Self::publication`] (the initial publication after a
/// recorded session's history is replayed).
///
/// ```
/// use ah_analytics::SessionPreventedHalts;
/// use ah_rest_api_contract::{SessionEvent, SessionPreventedHaltLeafCount};
///
/// let mut halts = SessionPreventedHalts::new("sess-1");
/// // One stall incident, recorded twice (the intervention was retried).
/// let first = SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 10);
/// let retry = SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 11);
/// assert_eq!(
///     halts.publish_after(&first),
///     Some(SessionEvent::prevented_halts(
///         vec![SessionPreventedHaltLeafCount::new("stall.interactive", 1)],
///         10,
///     ))
/// );
/// // The retry is the same episode: nothing to publish.
/// assert_eq!(halts.publish_after(&retry), None);
/// assert_eq!(halts.count(), 1);
/// ```
#[derive(Debug)]
pub struct SessionPreventedHalts {
    /// The session the episodes are attributed to; part of every dedup key.
    ctx: SessionContext,
    /// The one counting rule (selection + per-episode dedup + leaf).
    derivation: PreventedHaltsDerivation,
    /// Episodes counted per leaf, indexed like [`leaf::LEAVES`] — the
    /// published level. Their sum is the count.
    per_leaf: Vec<u64>,
}

impl std::fmt::Debug for PreventedHaltsDerivation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let seen = match self.state.lock() {
            Ok(guard) => guard.counted.len(),
            Err(poisoned) => poisoned.into_inner().counted.len(),
        };
        f.debug_struct("PreventedHaltsDerivation")
            .field("episodes_seen", &seen)
            .finish()
    }
}

impl SessionPreventedHalts {
    /// A fresh fold for `session_id`, with an empty dedup set and a count of
    /// zero.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self::with_context(SessionContext::new(session_id))
    }

    /// [`Self::new`] for a host that already holds the session's analytics
    /// context (its role / project / context window).
    pub fn with_context(ctx: SessionContext) -> Self {
        Self {
            ctx,
            derivation: PreventedHaltsDerivation::new(),
            per_leaf: vec![0; leaf::LEAVES.len()],
        }
    }

    /// The session's prevented-halts count as folded so far: the sum of
    /// [`Self::leaves`].
    pub fn count(&self) -> u64 {
        self.per_leaf.iter().sum()
    }

    /// The non-zero leaves folded so far, in the order of [`leaf::LEAVES`].
    pub fn leaves(&self) -> Vec<(&'static leaf::Leaf, u64)> {
        leaf::LEAVES
            .iter()
            .zip(&self.per_leaf)
            .filter(|(_, count)| **count > 0)
            .map(|(leaf, count)| (leaf, *count))
            .collect()
    }

    /// The publication of the current level, stamped `timestamp`. A host
    /// sends this once it has folded a session's existing history, so a
    /// surface that joins an already-running or already-finished session is
    /// told the level without replaying anything itself.
    pub fn publication(&self, timestamp: u64) -> SessionEvent {
        SessionEvent::prevented_halts(
            self.leaves()
                .into_iter()
                .map(|(leaf, count)| SessionPreventedHaltLeafCount::new(leaf.key, count))
                .collect(),
            timestamp,
        )
    }

    /// Fold one of the session's recorded events and return the publication to
    /// forward after it, or `None` when the level did not change (every event
    /// that is not a prevented halt, every retried record of an episode
    /// already counted, and a refinement that leaves its episode where it
    /// was).
    ///
    /// This is the production publication path: a host that forwards what this
    /// returns publishes exactly the derivation's level, and a host that drops
    /// it publishes nothing at all.
    pub fn publish_after(&mut self, event: &SessionEvent) -> Option<SessionEvent> {
        self.fold(event).then(|| self.publication(event.timestamp()))
    }

    /// Fold one event; `true` when it changed the level: it opened a
    /// prevented-halt episode not yet counted, or a refinement moved an
    /// episode counted earlier to another leaf.
    pub fn fold(&mut self, event: &SessionEvent) -> bool {
        self.fold_sighting(event).is_some()
    }

    /// [`Self::fold`], returning what the event did to the episodes: the
    /// derivation's [`Sighting`], already applied to the level.
    fn fold_sighting(&mut self, event: &SessionEvent) -> Option<Sighting> {
        let sighting = self.derivation.sight(&self.ctx, event)?;
        match &sighting {
            Sighting::Counted { leaf, .. } => self.add(leaf, 1),
            Sighting::Moved { from, to, .. } => {
                self.add(from, -1);
                self.add(to, 1);
            }
        }
        Some(sighting)
    }

    /// Move `leaf`'s count by `delta`. Every leaf the derivation names is a
    /// row of [`leaf::LEAVES`] (`leaf::by_key` guarantees it), and a move
    /// takes back only a count the same fold added, so neither the lookup nor
    /// the subtraction can miss; both stay total anyway.
    fn add(&mut self, leaf: &leaf::Leaf, delta: i64) {
        if let Some(slot) = leaf::order_of(leaf.key).and_then(|at| self.per_leaf.get_mut(at)) {
            *slot = slot.saturating_add_signed(delta);
        }
    }

    /// Fold `events` (a session's history) and return the one publication that
    /// summarises them, stamped with the last folded event's timestamp.
    ///
    /// A host serving a recorded or already-running session publishes this
    /// before the live tail: the surface starts from the right level instead
    /// of from zero. It is returned even when the count is zero, because
    /// "nothing was prevented" is a known fact a surface should show, distinct
    /// from "not yet told".
    pub fn publish_history(&mut self, events: &[SessionEvent]) -> SessionEvent {
        self.fold_history(events, |_, _| {})
    }

    /// Fold `events` like [`Self::publish_history`] and also return the
    /// episodes the fold counted, each in the leaf it **ends** in: an episode a
    /// later refinement moved is listed in the leaf it was moved to.
    ///
    /// This is the diagnostic view of the same fold — the developer tool of
    /// `specs/Prevented-Halts-Metric.md` § "The developer tool" lists it — so
    /// the episodes are exactly those behind the publication: one per counted
    /// episode, and per leaf as many as the publication's count for that leaf.
    pub fn episodes_of_history(&mut self, events: &[SessionEvent]) -> PreventedHaltEpisodes {
        let mut episodes: Vec<FoldedEpisode> = Vec::new();
        // Where each counted episode sits in `episodes`, by the derivation's
        // episode key, so a later `Moved` finds it.
        let mut at: HashMap<String, usize> = HashMap::new();
        let publication = self.fold_history(events, |event, sighting| match sighting {
            Sighting::Counted {
                leaf, episode_key, ..
            } => {
                // A `Counted` sighting comes only from an event
                // `episode_of` selects, or from an overload-resume close the
                // fold counted (a refinement never counts), so this always
                // matches; staying total costs nothing.
                let episode = match event {
                    SessionEvent::OverloadResume(resume) => Some(resumed_overload_episode(resume)),
                    _ => PreventedHaltsDerivation::episode_of(event),
                };
                if let Some(episode) = episode {
                    at.insert(episode_key.clone(), episodes.len());
                    episodes.push(FoldedEpisode {
                        timestamp: event.timestamp(),
                        leaf,
                        source: episode.source,
                        dedup_key: episode.dedup_key,
                    });
                }
            }
            Sighting::Moved {
                to, episode_key, ..
            } => {
                if let Some(episode) = at.get(episode_key).and_then(|i| episodes.get_mut(*i)) {
                    episode.leaf = *to;
                }
            }
        });
        PreventedHaltEpisodes {
            session_id: self.ctx.session_id.clone(),
            episodes,
            publication,
        }
    }

    /// Fold `events`, telling `observe` about every sighting, and return the
    /// publication of the resulting level stamped with the latest folded
    /// event's timestamp. The one history fold behind
    /// [`Self::publish_history`] and [`Self::episodes_of_history`].
    fn fold_history(
        &mut self,
        events: &[SessionEvent],
        mut observe: impl FnMut(&SessionEvent, &Sighting),
    ) -> SessionEvent {
        let mut timestamp = 0;
        for event in events {
            if let Some(sighting) = self.fold_sighting(event) {
                observe(event, &sighting);
            }
            timestamp = timestamp.max(event.timestamp());
        }
        self.publication(timestamp)
    }
}

/// One counted prevented-halt episode as a whole fold leaves it
/// ([`SessionPreventedHalts::episodes_of_history`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldedEpisode {
    /// The timestamp of the event the episode was counted from (its first
    /// sighting; a retried record of it is not listed again).
    pub timestamp: u64,
    /// The leaf the episode is counted in at the end of the fold, after any
    /// refinement moved it.
    pub leaf: &'static leaf::Leaf,
    /// The Counted-Events row it was selected by ([`source`]).
    pub source: &'static str,
    /// Its identity within the session and source, as
    /// [`Episode::dedup_key`]: the dedup key's components after the session
    /// id, joined by `U+001F` ([`Self::dedup_key_parts`] splits them).
    pub dedup_key: String,
}

impl FoldedEpisode {
    /// The components of [`Self::dedup_key`] (one for most sources; the
    /// rotated-to account and the restart sequence add a second).
    pub fn dedup_key_parts(&self) -> Vec<&str> {
        self.dedup_key.split('\u{1f}').collect()
    }
}

/// The episodes a session's history counted and the level they publish
/// ([`SessionPreventedHalts::episodes_of_history`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreventedHaltEpisodes {
    /// The session the episodes are attributed to (empty when the host did
    /// not know it).
    pub session_id: String,
    /// Every counted episode, in the order it was first sighted, each in its
    /// final leaf.
    pub episodes: Vec<FoldedEpisode>,
    /// The publication of the level at the end of the fold — exactly what
    /// [`SessionPreventedHalts::publish_history`] returns for the same
    /// history: the non-zero leaves in table order, and their sum.
    pub publication: SessionEvent,
}

// ---------------------------------------------------------------------------
// OpenTelemetry export (OpenTelemetry-Observability-Export milestone M3)
// ---------------------------------------------------------------------------

#[cfg(feature = "otel")]
pub use otel_export::*;

/// The `ah.prevented_halts.count` export (feature `otel`).
#[cfg(feature = "otel")]
mod otel_export {
    use super::*;

    /// The `ah.prevented_halts.count` instrument
    /// (`specs/OpenTelemetry-Observability-Export.md` § "OpenTelemetry Metrics"):
    /// a monotonic counter of deduplicated prevented-halt episodes, by
    /// `ah.prevented_halts.leaf`, `ah.recovery.source` and `ah.role`.
    pub const PREVENTED_HALTS_COUNT: ah_otel::Instrument = ah_otel::Instrument {
        name: "ah.prevented_halts.count",
        description: "Prevented-halt recoveries: episodes in which Agent Harbor kept a session working \
                      instead of letting it stall",
        unit: "{recovery}",
        kind: ah_otel::InstrumentKind::Counter,
        value_type: ah_otel::ValueType::Int,
    };

    /// Session span attribute: the cumulative prevented-halts count of the
    /// session.
    pub const ATTR_ANTI_HALTING_RECOVERIES: &str = "ah.anti_halting.recoveries";
    /// Metric attribute: the recovery source (the Counted-Events row).
    pub const ATTR_RECOVERY_SOURCE: &str = "ah.recovery.source";
    /// Metric attribute: the leaf key ([`leaf::Leaf::key`]), the same key the
    /// analytics store's `PreventedHalt` counter is keyed by
    /// (`specs/Prevented-Halts-Metric.md` § "Publication of the leaves").
    pub const ATTR_PREVENTED_HALTS_LEAF: &str = "ah.prevented_halts.leaf";

    /// The exported `ah.recovery.source` value of a leaf: the coarse source
    /// the OpenTelemetry spec's metrics table names, kept beside the leaf key
    /// so dashboards that group by source keep working. It is a function of
    /// the leaf (each leaf belongs to exactly one Counted-Events row).
    pub fn recovery_source(leaf: &leaf::Leaf) -> &'static str {
        match leaf.key {
            leaf::PROXY_ROTATION_LIMIT | leaf::PROXY_ROTATION_AUTH => "proxy_credential_rotation",
            leaf::PROXY_RATE_LIMIT | leaf::PROXY_OVERLOAD => "proxy_rate_limit_absorb",
            leaf::PROXY_OVERLOAD_RESUME => "proxy_overload_resume",
            leaf::LOOP_DISPATCHER_RESTART => "dispatcher_restart",
            leaf::MANAGER_ANSWER | leaf::MANAGER_CONTINUE => "manager_reply",
            // Every diagnosed stall and the accepted safety prompt: the
            // anti-halting `AntiHaltingResumeConfirmed` row.
            _ if leaf.group == leaf::GROUP_STALL || leaf.group == leaf::SOURCE_SAFETY => {
                "anti_halting_resume"
            }
            _ => "unknown",
        }
    }

    /// Exports one session's prevented halts to OpenTelemetry: each episode the
    /// [`PreventedHaltsDerivation`] counts (its dedup key seen for the first
    /// time) increments `ah.prevented_halts.count` once, in its leaf, and the
    /// session's cumulative `ah.anti_halting.recoveries`; a retried record of
    /// the same episode increments neither.
    ///
    /// The counter is monotonic, so an episode is exported only once its
    /// leaf is final: an episode a refinement may still move
    /// ([`Sighting::Counted`] `refinable`) is held until its refinement is
    /// observed, or until the next other event is (producers write the
    /// refinement right after the event it refines, so anything else means
    /// none is coming), or until [`Self::flush`]. A refinement that arrives
    /// after its episode was exported (another event slipped between them)
    /// cannot move the exported point; the store counter, which can take a
    /// count back, still moves it.
    #[derive(Default)]
    pub struct PreventedHaltsExporter {
        derivation: PreventedHaltsDerivation,
        recoveries: std::sync::atomic::AtomicU64,
        /// The counted episode whose leaf a refinement may still change, and
        /// its leaf so far.
        held: Mutex<Option<(String, &'static leaf::Leaf)>>,
    }

    impl PreventedHaltsExporter {
        /// A fresh exporter (empty dedup set, zero recoveries) for one session.
        pub fn new() -> Self {
            Self::default()
        }

        /// Observe one recorded event. Every episode whose leaf this event
        /// made final is recorded on `emitter` (when exporting) and returned,
        /// in order: an episode held for its refinement, then this event's
        /// own episode when nothing can move it.
        pub fn observe(
            &self,
            ctx: &SessionContext,
            event: &SessionEvent,
            emitter: Option<&ah_otel::TelemetryEmitter>,
        ) -> Vec<&'static leaf::Leaf> {
            self.observe_in(ctx, event, emitter, None)
        }

        /// [`Self::observe`] for an event recorded inside the trace
        /// `exemplar` (the session's current turn): presets that ask for
        /// exemplars attach it to the counter's point.
        pub fn observe_in(
            &self,
            ctx: &SessionContext,
            event: &SessionEvent,
            emitter: Option<&ah_otel::TelemetryEmitter>,
            exemplar: Option<&ah_otel::TraceContext>,
        ) -> Vec<&'static leaf::Leaf> {
            let sighting = self.derivation.sight(ctx, event);
            let mut held = match self.held.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            let mut exported = Vec::new();
            // The refinement of the held episode: export it in its final leaf.
            if let Some(Sighting::Moved {
                to, episode_key, ..
            }) = &sighting
            {
                if held.as_ref().is_some_and(|(key, _)| key == episode_key) {
                    *held = None;
                    self.export(ctx, to, emitter, exemplar);
                    exported.push(*to);
                    return exported;
                }
            }
            // A refinement that left the held episode where it was finalises
            // it too, and so does any other event: none is coming.
            if let Some((_, leaf)) = held.take() {
                self.export(ctx, leaf, emitter, exemplar);
                exported.push(leaf);
            }
            if let Some(Sighting::Counted {
                leaf,
                refinable,
                episode_key,
            }) = sighting
            {
                self.recoveries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if refinable {
                    *held = Some((episode_key, leaf));
                } else {
                    self.export(ctx, leaf, emitter, exemplar);
                    exported.push(leaf);
                }
            }
            exported
        }

        /// Export the episode still held for its refinement, if any, in the
        /// leaf it has: called when no more events will be observed (the
        /// session ended). Returns it.
        pub fn flush(
            &self,
            ctx: &SessionContext,
            emitter: Option<&ah_otel::TelemetryEmitter>,
            exemplar: Option<&ah_otel::TraceContext>,
        ) -> Option<&'static leaf::Leaf> {
            let held = match self.held.lock() {
                Ok(mut guard) => guard.take(),
                Err(poisoned) => poisoned.into_inner().take(),
            };
            let (_, leaf) = held?;
            self.export(ctx, leaf, emitter, exemplar);
            Some(leaf)
        }

        /// Increment `ah.prevented_halts.count` once, in `leaf`.
        fn export(
            &self,
            ctx: &SessionContext,
            leaf: &'static leaf::Leaf,
            emitter: Option<&ah_otel::TelemetryEmitter>,
            exemplar: Option<&ah_otel::TraceContext>,
        ) {
            let Some(emitter) = emitter else { return };
            let mut attributes = vec![
                ah_otel::Attribute::new(ATTR_PREVENTED_HALTS_LEAF, leaf.key),
                ah_otel::Attribute::new(ATTR_RECOVERY_SOURCE, recovery_source(leaf)),
            ];
            if let Some(role) = &ctx.role {
                attributes.push(ah_otel::Attribute::new("ah.role", role.as_str()));
            }
            emitter.record_metric_in(&PREVENTED_HALTS_COUNT, 1.0, attributes, exemplar);
        }

        /// The session's cumulative prevented-halts count so far.
        pub fn recoveries(&self) -> u64 {
            self.recoveries.load(std::sync::atomic::Ordering::Relaxed)
        }

        /// Stamp `ah.anti_halting.recoveries` (the cumulative count) on the
        /// session's `ah.session` span.
        pub fn stamp_session_span(&self, span: &mut ah_otel::SpanRecord) {
            span.set_attribute(ATTR_ANTI_HALTING_RECOVERIES, self.recoveries());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processor::MetricProcessor;

    fn manager_resume(ts: u64) -> SessionEvent {
        SessionEvent::session_resumed(SessionDeliverer::Manager, ts)
    }

    fn human_resume(ts: u64) -> SessionEvent {
        SessionEvent::session_resumed(SessionDeliverer::Human, ts)
    }

    fn count(store: &AnalyticsStore, session: &str, leaf_key: &str) -> u64 {
        store.counter(
            &Scope::Session(session.to_string()),
            &Metric::PreventedHalt,
            &leaf::counter_bucket(leaf_key),
        )
    }

    #[test]
    fn registers_on_processor_without_touching_it() {
        let mut processor = MetricProcessor::empty();
        processor.register(Box::new(PreventedHaltsDerivation::new()));
        assert!(processor.derivation_names().contains(&"prevented_halts"));
    }

    #[test]
    fn manager_resume_counts_non_manager_does_not() {
        let processor = {
            let mut p = MetricProcessor::empty();
            p.register(Box::new(PreventedHaltsDerivation::new()));
            p
        };
        let ctx = SessionContext::new("s1");
        let events = vec![manager_resume(1), human_resume(2)];
        let mut store = AnalyticsStore::new();
        processor.process(&ctx, &events, &mut store);
        assert_eq!(count(&store, "s1", leaf::MANAGER_CONTINUE), 1);
    }

    /// One overload-resume event of episode `episode` (sequence `seq`).
    fn resume(episode: &str, state: &str, reason: &str, ts: u64) -> SessionEvent {
        SessionEvent::overload_resume(episode, state, reason, "seq", 1, 50, ts)
    }

    /// A wake of `episode` whose probe `probe` found, `prompted` when it
    /// had the recorder type the resume prompt.
    fn wake(episode: &str, attempt: u32, prompted: bool, ts: u64) -> SessionEvent {
        let mut event = resume(episode, "wake", "", ts);
        if let SessionEvent::OverloadResume(wake) = &mut event {
            wake.attempt = attempt;
            wake.probe = if prompted {
                b"recovered".to_vec()
            } else {
                b"overloaded".to_vec()
            };
            wake.prompted = prompted;
        }
        event
    }

    /// The proxy's hand-off of sequence `seq`: not itself a prevented halt
    /// (the overload reached the agent).
    fn handed_off() -> SessionEvent {
        SessionEvent::ProxyOverloadHold(ah_rest_api_contract::SessionProxyOverloadHoldEvent {
            sequence_id: b"seq".to_vec(),
            phase: b"handed_off".to_vec(),
            outcome: Vec::new(),
            transport: b"mitm-http".to_vec(),
            attempts: 1,
            waited_ms: 50,
            retry_after_secs: 1,
            handoffs: 1,
            held_ms: 50,
            timestamp: 5,
        })
    }

    fn closed(episode: &str, reason: &str, ts: u64) -> SessionEvent {
        resume(episode, "closed", reason, ts)
    }

    /// Fold `events` of session `s1` through one derivation; the store.
    fn fold(events: &[SessionEvent]) -> AnalyticsStore {
        fold_sessions(&[("s1", events)])
    }

    /// Fold each session's events, in turn, through ONE derivation, as the
    /// analytics endpoint replays every in-scope session through one
    /// processor.
    fn fold_sessions(sessions: &[(&str, &[SessionEvent])]) -> AnalyticsStore {
        let mut processor = MetricProcessor::empty();
        processor.register(Box::new(PreventedHaltsDerivation::new()));
        let mut store = AnalyticsStore::new();
        for (session, events) in sessions {
            processor.process(&SessionContext::new(*session), events, &mut store);
        }
        store
    }

    fn total(store: &AnalyticsStore, session: &str) -> u64 {
        let scope = Scope::Session(session.to_string());
        store
            .counters()
            .filter(|c| c.scope == scope && c.metric == Metric::PreventedHalt)
            .map(|c| c.value)
            .sum()
    }

    /// D6: an overload-resume episode that closed `llm_traffic_succeeded`
    /// after the recorder typed its prompt is ONE prevented halt, however
    /// many wakes it took, and a re-recorded close does not count again.
    #[test]
    fn a_resumed_overload_episode_counts_once() {
        let store = fold(&[
            handed_off(),
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, false, 20),
            wake("seq#1", 2, true, 30),
            closed("seq#1", "llm_traffic_succeeded", 40),
            closed("seq#1", "llm_traffic_succeeded", 40),
        ]);
        assert_eq!(count(&store, "s1", leaf::PROXY_OVERLOAD_RESUME), 1);
        assert_eq!(total(&store, "s1"), 1, "nothing else counted");
    }

    /// A prompted episode that ended any other way prevented nothing: a
    /// human took over, the session ended, or the attempts ran out. An
    /// episode that closed `llm_traffic_succeeded` with no prompt typed
    /// (the agent's own re-send got through) was not resumed by Agent
    /// Harbor. Neither counts.
    #[test]
    fn an_episode_not_resumed_by_its_prompt_does_not_count() {
        for reason in ["human_input", "session_ended", "attempts_exhausted"] {
            let store = fold(&[
                resume("seq#1", "opened", "turn_ended_after_handoff", 10),
                wake("seq#1", 1, true, 20),
                closed("seq#1", reason, 30),
            ]);
            assert_eq!(total(&store, "s1"), 0, "{reason}");
        }
        let store = fold(&[
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, false, 20),
            closed("seq#1", "llm_traffic_succeeded", 30),
        ]);
        assert_eq!(total(&store, "s1"), 0, "no prompt was typed");
    }

    /// The resumed turn's request may itself meet an overload the proxy
    /// absorbs: its `ProxyRateLimitAbsorbed` is the answer that ends the
    /// held sequence and closes the episode, one halt prevented, counted
    /// once as the episode. An absorbed overload outside that window (before
    /// the prompt, after the close) is its own episode and counts.
    #[test]
    fn the_resumed_turns_absorbed_overload_folds_into_the_episode() {
        let store = fold(&[
            SessionEvent::proxy_rate_limit_absorbed("req-before", 1, 50, 5),
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, true, 20),
            SessionEvent::proxy_rate_limit_absorbed("req-resumed", 2, 100, 30),
            closed("seq#1", "llm_traffic_succeeded", 31),
            SessionEvent::proxy_rate_limit_absorbed("req-after", 1, 50, 40),
        ]);
        assert_eq!(count(&store, "s1", leaf::PROXY_OVERLOAD_RESUME), 1);
        assert_eq!(
            count(&store, "s1", leaf::PROXY_RATE_LIMIT),
            2,
            "the absorbed overloads before the prompt and after the close"
        );
        assert_eq!(total(&store, "s1"), 3);
    }

    /// D6b: an episode closed `abandoned` (it outlived its schedule, or the
    /// recorder that took the recording over found it open) is no resumed
    /// session, and its close ends the window: the session's absorbed
    /// overloads after it count again as their own episodes.
    #[test]
    fn an_abandoned_episode_ends_the_fold_and_does_not_count() {
        let store = fold(&[
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, true, 20),
            SessionEvent::proxy_rate_limit_absorbed("req-resumed", 1, 50, 25),
            closed("seq#1", "abandoned", 30),
            SessionEvent::proxy_rate_limit_absorbed("req-after", 1, 50, 40),
        ]);
        assert_eq!(count(&store, "s1", leaf::PROXY_OVERLOAD_RESUME), 0);
        assert_eq!(
            count(&store, "s1", leaf::PROXY_RATE_LIMIT),
            1,
            "the absorbed overload after the close"
        );
        assert_eq!(total(&store, "s1"), 1);
    }

    /// One derivation replays many sessions: a resumed turn open in one
    /// session folds only that session's absorbed overloads, and the same
    /// episode id in two sessions is two episodes.
    #[test]
    fn a_resume_window_belongs_to_its_session() {
        let a = [
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, true, 20),
        ];
        let b = [
            SessionEvent::proxy_rate_limit_absorbed("req-b", 1, 50, 25),
            resume("seq#1", "opened", "turn_ended_after_handoff", 30),
            wake("seq#1", 1, true, 31),
            closed("seq#1", "llm_traffic_succeeded", 32),
        ];
        let store = fold_sessions(&[("s1", &a), ("s2", &b)]);
        assert_eq!(total(&store, "s1"), 0, "still resuming");
        assert_eq!(count(&store, "s2", leaf::PROXY_RATE_LIMIT), 1);
        assert_eq!(count(&store, "s2", leaf::PROXY_OVERLOAD_RESUME), 1);
    }

    #[test]
    fn distinct_manager_resumes_each_count() {
        let processor = {
            let mut p = MetricProcessor::empty();
            p.register(Box::new(PreventedHaltsDerivation::new()));
            p
        };
        let ctx = SessionContext::new("s1");
        let events = vec![manager_resume(1), manager_resume(5)];
        let mut store = AnalyticsStore::new();
        processor.process(&ctx, &events, &mut store);
        assert_eq!(count(&store, "s1", leaf::MANAGER_CONTINUE), 2);
    }

    /// The episode list of a history is the fold behind its publication: one
    /// entry per counted episode (a retried record is not listed again), each
    /// in its **final** leaf — a hold whose reason arrives after other
    /// episodes is listed as the overload it was moved to — and the
    /// publication is exactly `publish_history`'s for the same history.
    ///
    /// @spec specs/Prevented-Halts-Metric.md#the-developer-tool
    #[test]
    fn episodes_of_history_lists_final_leaves_behind_the_publication() {
        use ah_rest_api_contract::{AwaitingInputKind, ProxyHoldReason};
        let history = vec![
            SessionEvent::proxy_rate_limit_absorbed("req-o", 2, 1_500, 10),
            SessionEvent::anti_halting_resume_confirmed("iv-1", "deadlock", 11),
            SessionEvent::anti_halting_resume_confirmed("iv-1", "deadlock", 12),
            SessionEvent::dispatcher_restarted("camp", 3, 13),
            manager_resume(14),
            SessionEvent::session_resumed_kind(AwaitingInputKind::QuestionPending, 14),
            SessionEvent::proxy_rate_limit_absorbed_reason("req-o", ProxyHoldReason::Overload, 15),
        ];

        let listed = SessionPreventedHalts::new("s1").episodes_of_history(&history);
        let published = SessionPreventedHalts::new("s1").publish_history(&history);
        assert_eq!(listed.publication, published, "the same fold publishes");
        assert_eq!(listed.session_id, "s1");

        let rows: Vec<(u64, &str, &str, Vec<&str>)> = listed
            .episodes
            .iter()
            .map(|e| (e.timestamp, e.leaf.key, e.source, e.dedup_key_parts()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    10,
                    leaf::PROXY_OVERLOAD,
                    source::PROXY_RATE_LIMIT,
                    vec!["req-o"]
                ),
                (11, leaf::STALL_DEADLOCK, source::ANTI_HALTING, vec!["iv-1"]),
                (
                    13,
                    leaf::LOOP_DISPATCHER_RESTART,
                    source::DISPATCHER_RESTART,
                    vec!["camp", "3"]
                ),
                (14, leaf::MANAGER_ANSWER, source::MANAGER_RESUME, vec!["14"]),
            ]
        );

        // Per leaf, the listed episodes add up to the published counts.
        let SessionEvent::PreventedHalts(level) = &listed.publication else {
            panic!("a prevented-halts publication: {:?}", listed.publication);
        };
        assert_eq!(level.count, listed.episodes.len() as u64);
        for entry in &level.leaves {
            let key = String::from_utf8_lossy(&entry.leaf);
            let listed_here = listed.episodes.iter().filter(|e| e.leaf.key == key).count();
            assert_eq!(listed_here as u64, entry.count, "leaf {key}");
        }
    }

    /// A history with no prevented halt lists none and publishes zero.
    #[test]
    fn episodes_of_history_of_a_quiet_session_is_empty() {
        let listed = SessionPreventedHalts::new("s1").episodes_of_history(&[human_resume(1)]);
        assert!(listed.episodes.is_empty());
        assert_eq!(
            listed.publication,
            SessionPreventedHalts::new("s1").publish_history(&[human_resume(1)])
        );
    }
}

#[cfg(test)]
#[cfg(feature = "otel")]
mod otel_verification {
    //! OpenTelemetry-Observability-Export M3 verification: the prevented-halts
    //! counter, the session span's `ah.anti_halting.recoveries`, and the
    //! resource / token / cost metrics, as an OTLP collector receives them.
    //!
    //! Mocks, and why: the only stand-in is the in-process OTLP/HTTP
    //! collector (`ah_otel::test_support::OtlpHttpReceiver`). The assertions
    //! are about what a collector actually receives — the decoded metric
    //! points and spans of the requests the real exporter sent over a real
    //! socket — and tests have no network or vendor account. It speaks the
    //! real OTLP/HTTP contract with the official protobuf messages. The
    //! events are the real `SessionEvent` constructors the source subsystems
    //! record with; the derivation, the bridge, the scrubbing emitter and the
    //! exporter run unmodified.

    use super::*;
    use crate::otel::{SessionMetricLabels, SessionMetricsBridge};
    use ah_otel::test_support::{OtlpHttpReceiver, ReceivedPoint, TestLog, span_int_attribute};
    use ah_otel::{ContentPolicy, ExportPipeline, SpanKind, SpanRecord, TelemetryEmitter};
    use std::time::Duration;

    fn emitter(receiver: &OtlpHttpReceiver) -> TelemetryEmitter {
        let config = otel_config(receiver.endpoint());
        let settings = ah_otel::ExporterSettings::from_config(&config, |_| None).expect("settings");
        TelemetryEmitter::new(
            ExportPipeline::start(settings).expect("pipeline"),
            ah_otel::TelemetryShield::without_session_secrets(),
            ContentPolicy::default(),
        )
    }

    fn otel_config(endpoint: &str) -> ah_config_types::telemetry::OtelConfig {
        serde_json::from_value(serde_json::json!({
            "enabled": true,
            "endpoint": endpoint,
            "protocol": "otlp-http",
            "scheduled_delay_ms": 50,
            "export_timeout_ms": 5000,
        }))
        .expect("valid [telemetry.otel]")
    }

    fn llm_request(timestamp: u64) -> SessionEvent {
        use ah_rest_api_contract::{
            SessionLlmRequestCapture, SessionLlmRequestEvent, TokenUsage, TokenUsageSource,
        };
        SessionEvent::LlmRequest(SessionLlmRequestEvent {
            model: b"claude-sonnet-4-5".to_vec(),
            message_count: 3,
            response_summary: b"...".to_vec(),
            has_tool_calls: false,
            usage: Some(std::sync::Arc::new(TokenUsage {
                source: TokenUsageSource::ProviderReported,
                input_tokens: Some(1000),
                output_tokens: Some(200),
                cache_read_input_tokens: Some(4000),
                ..TokenUsage::default()
            })),
            serving_credential_account: None,
            is_session_tied: true,
            timestamp,
            capture: Some(std::sync::Arc::new(SessionLlmRequestCapture {
                provider_host: Some(b"api.anthropic.com".to_vec()),
                ..Default::default()
            })),
        })
    }

    fn value(points: &[ReceivedPoint], key: &str, value: &str) -> Option<f64> {
        points
            .iter()
            .find(|p| p.attributes.get(key).map(String::as_str) == Some(value))
            .map(|p| p.value)
    }

    #[tokio::test]
    async fn test_analytics_prevented_halts_and_resource_metrics_export_to_otlp() {
        let mut log = TestLog::new("analytics-prevented-halts-otlp");
        let receiver = OtlpHttpReceiver::start().await;
        let emitter = emitter(&receiver);
        let ctx = SessionContext {
            session_id: "sess-otel".into(),
            role: Some("implementer".into()),
            project_id: None,
            context_window_tokens: None,
        };
        let bridge = SessionMetricsBridge::new(
            emitter.clone(),
            ctx,
            SessionMetricLabels {
                campaign_id: Some("campaign-7".into()),
                team_id: Some("team-a".into()),
                sandbox_type: Some("linux-sandbox".into()),
            },
        );

        // One recovery from each of the five sources, each followed by a
        // retried record of the same episode (the negative control), and a
        // human-answered resume that is no prevented halt at all.
        let events = [
            SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 10),
            SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 11),
            SessionEvent::proxy_rate_limit_absorbed("req-2", 1, 1000, 12),
            SessionEvent::proxy_rate_limit_absorbed("req-2", 2, 2000, 13),
            SessionEvent::proxy_rate_limit_absorbed("req-2", 3, 3000, 14),
            SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 15),
            SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 16),
            SessionEvent::dispatcher_restarted("camp-1", 1, 17),
            SessionEvent::dispatcher_restarted("camp-1", 1, 18),
            SessionEvent::session_resumed(SessionDeliverer::Manager, 19),
            SessionEvent::session_resumed(SessionDeliverer::Manager, 19),
            SessionEvent::session_resumed(SessionDeliverer::Human, 20),
            llm_request(1_792_454_400),
        ];
        let mut counted: Vec<_> = events.iter().flat_map(|event| bridge.observe(event)).collect();
        // The session ends: nothing is still waiting for a refinement here,
        // so the flush exports nothing more.
        counted.extend(bridge.flush(None));
        log.record("counted", &counted);

        // A two-second sampling window with one CPU-second, 64 KiB read and
        // 4 KiB written.
        let previous = crate::otel::ResourceSample {
            at: std::time::Instant::now(),
            cpu_time_us: 5_000_000,
            read_bytes: 1_000,
            write_bytes: 500,
        };
        let current = crate::otel::ResourceSample {
            at: previous.at + Duration::from_secs(2),
            cpu_time_us: 6_000_000,
            read_bytes: 1_000 + 65_536,
            write_bytes: 500 + 4_096,
        };
        bridge.observe_resource_window(&previous, &current);

        // The session span carries the cumulative count.
        let ids = ah_otel::SessionTraceIds::derive("campaign-7", "sess-otel");
        let mut session = SpanRecord::with_context(
            "ah.session",
            SpanKind::Internal,
            ids.session.clone(),
            Some(ids.campaign.span_id),
        );
        bridge.stamp_session_span(&mut session);
        emitter.emit(session);
        assert!(
            emitter.pipeline().flush(Duration::from_secs(20)).await,
            "flush"
        );

        // --- What the collector received -----------------------------------
        let halts = receiver.latest_points(PREVENTED_HALTS_COUNT.name);
        log.record("ah.prevented_halts.count", &halts);
        // Vacuity guard: five distinct labeled series, one increment each.
        let mut sources: Vec<_> = halts
            .iter()
            .filter_map(|p| p.attributes.get(ATTR_RECOVERY_SOURCE).cloned())
            .collect();
        sources.sort();
        assert_eq!(
            sources,
            [
                "anti_halting_resume",
                "dispatcher_restart",
                "manager_reply",
                "proxy_credential_rotation",
                "proxy_rate_limit_absorb",
            ]
        );
        // Each series is keyed by its leaf as well (M7 D1): the same keys the
        // store counter uses, with the source the leaf belongs to.
        let mut leaves: Vec<_> = halts
            .iter()
            .map(|p| {
                (
                    p.attributes.get(ATTR_PREVENTED_HALTS_LEAF).cloned(),
                    p.attributes.get(ATTR_RECOVERY_SOURCE).cloned(),
                )
            })
            .collect();
        leaves.sort();
        let some = |l: &str, s: &str| (Some(l.to_string()), Some(s.to_string()));
        assert_eq!(
            leaves,
            [
                some(leaf::LOOP_DISPATCHER_RESTART, "dispatcher_restart"),
                some(leaf::MANAGER_CONTINUE, "manager_reply"),
                some(leaf::PROXY_RATE_LIMIT, "proxy_rate_limit_absorb"),
                some(leaf::PROXY_ROTATION_AUTH, "proxy_credential_rotation"),
                some(leaf::STALL_INTERACTIVE, "anti_halting_resume"),
            ]
        );
        for point in &halts {
            // Negative control: the retried records of each episode did not
            // increment the exported counter a second (or third) time.
            assert_eq!(point.value, 1.0, "{point:?}");
            assert_eq!((point.kind, point.monotonic), ("sum", true));
            assert_eq!(point.unit, "{recovery}");
            assert_eq!(
                point.attributes.get("ah.role").map(String::as_str),
                Some("implementer")
            );
        }
        let spans = receiver.spans();
        log.record("spans", &spans);
        let session = spans.iter().find(|s| s.name == "ah.session").expect("session span");
        assert_eq!(
            span_int_attribute(session, ATTR_ANTI_HALTING_RECOVERIES),
            Some(5)
        );
        // The bridge reported the same five episodes it exported.
        assert_eq!(counted.len(), 5, "each episode counts once: {counted:?}");

        // Token usage per type, from the derivation's dialect-independent
        // split; the cost from the built-in price table.
        let tokens = receiver.latest_points(crate::otel::TOKEN_USAGE.name);
        log.record("gen_ai.client.token.usage", &tokens);
        assert_eq!(value(&tokens, "gen_ai.token.type", "input"), Some(1000.0));
        assert_eq!(value(&tokens, "gen_ai.token.type", "output"), Some(200.0));
        assert_eq!(
            value(&tokens, "gen_ai.token.type", "cache_read"),
            Some(4000.0)
        );
        assert!(tokens.iter().all(|p| p.kind == "histogram"
            && p.attributes.get("gen_ai.system").map(String::as_str) == Some("anthropic")
            && p.attributes.get("gen_ai.request.model").map(String::as_str)
                == Some("claude-sonnet-4-5")
            && p.attributes.get("ah.campaign_id").map(String::as_str) == Some("campaign-7")));
        let cost = receiver.latest_points(crate::otel::LLM_COST_USD.name);
        log.record("ah.llm.cost.usd", &cost);
        assert_eq!(cost.len(), 1);
        // 1000 × $3/M + 4000 × $0.30/M + 200 × $15/M.
        assert!((cost[0].value - 0.0072).abs() < 1e-9, "{cost:?}");
        assert_eq!(
            cost[0].attributes.get("ah.team_id").map(String::as_str),
            Some("team-a")
        );

        let cpu = receiver.latest_points(crate::otel::SESSION_CPU_UTILIZATION.name);
        log.record("ah.session.cpu.utilization", &cpu);
        assert_eq!(cpu.len(), 1);
        assert!((cpu[0].value - 0.5).abs() < 1e-9, "{cpu:?}");
        assert_eq!(
            cpu[0].attributes.get("ah.sandbox_type").map(String::as_str),
            Some("linux-sandbox")
        );
        let io = receiver.latest_points(crate::otel::SESSION_IO_BYTES.name);
        log.record("ah.session.io.bytes", &io);
        let mut by_direction: Vec<_> = io
            .iter()
            .map(|point| {
                assert_eq!(point.unit, "By");
                assert_eq!(
                    point.attributes.get("ah.session_id").map(String::as_str),
                    Some("sess-otel")
                );
                (
                    point.attributes.get(crate::otel::ATTR_IO_DIRECTION).cloned(),
                    point.value,
                )
            })
            .collect();
        by_direction.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            by_direction,
            vec![
                (Some("read".to_string()), 65_536.0),
                (Some("write".to_string()), 4_096.0)
            ]
        );
    }

    /// Session-Analytics M7 D2: the monotonic counter exports an episode in
    /// the leaf its refinement gives it — an overload hold as
    /// `proxy.overload`, the Manager's answer as `manager.answer` — never
    /// first in the leaf the event alone proves; a hold recorded without its
    /// reason, the session's last event, is exported as `proxy.rate_limit`
    /// when the session ends.
    #[tokio::test]
    async fn refined_episodes_export_once_in_their_final_leaf() {
        let mut log = TestLog::new("analytics-prevented-halts-refined-otlp");
        let receiver = OtlpHttpReceiver::start().await;
        let emitter = emitter(&receiver);
        let bridge = SessionMetricsBridge::new(
            emitter.clone(),
            SessionContext::new("sess-refined"),
            SessionMetricLabels::default(),
        );
        let mut events = SessionEvent::proxy_rate_limit_absorbed_pair(
            "req-9",
            6,
            3150,
            ah_rest_api_contract::ProxyHoldReason::Overload,
            30,
        );
        events.extend(SessionEvent::session_resumed_pair(
            SessionEvent::session_resumed(SessionDeliverer::Manager, 31),
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
        ));
        events.push(SessionEvent::proxy_rate_limit_absorbed(
            "req-10", 1, 500, 32,
        ));
        let mut exported: Vec<_> = Vec::new();
        for event in &events {
            exported.extend(bridge.observe(event).into_iter().map(|leaf| leaf.key));
        }
        assert_eq!(
            exported,
            [leaf::PROXY_OVERLOAD, leaf::MANAGER_ANSWER],
            "the legacy hold still waits for a refinement"
        );
        exported.extend(bridge.flush(None).map(|leaf| leaf.key));
        assert_eq!(bridge.flush(None), None, "flushed once");
        log.record("exported", &exported);
        assert!(
            emitter.pipeline().flush(Duration::from_secs(20)).await,
            "flush"
        );
        let halts = receiver.latest_points(PREVENTED_HALTS_COUNT.name);
        log.record("ah.prevented_halts.count", &halts);
        let mut leaves: Vec<_> = halts
            .iter()
            .map(|p| {
                (
                    p.attributes.get(ATTR_PREVENTED_HALTS_LEAF).cloned(),
                    p.value,
                )
            })
            .collect();
        leaves.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            leaves,
            vec![
                (Some(leaf::MANAGER_ANSWER.to_string()), 1.0),
                (Some(leaf::PROXY_OVERLOAD.to_string()), 1.0),
                (Some(leaf::PROXY_RATE_LIMIT.to_string()), 1.0),
            ],
            "one point per episode, each in its final leaf"
        );
    }
}
