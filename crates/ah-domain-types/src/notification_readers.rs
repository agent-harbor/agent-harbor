// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The names of a session's notification-queue **readers**, in one place
//! (`specs/Agent-Notification-Channel.md` § "The primitive: a session-scoped
//! queue").
//!
//! Every reader keeps its position in `agent_session_reader_cursors` under one
//! of these names. Several readers can deliver into the same agent — the
//! session's own `ah agent notifications`, the `native-hook` reader, the Active
//! Proxy note and TUI injection — and they keep each other from delivering
//! one event twice by reading each other's positions, so the names are part
//! of a contract between crates that do not depend on each other (the hook in
//! `ah-agents`, the monitor's presence in `ah-notification-routing`, the note
//! in `llm-api-proxy`, TUI injection in `ah-tui`). They live here, below all
//! of them, so the contract cannot drift; each crate re-exports the names it
//! owns.

pub use crate::proxy_note::PROXY_INJECT_READER;
pub use crate::tui_inject::TUI_INJECT_READER;

/// The `native-hook` reader (`ah agent notification-hook`, milestone M4).
pub const HOOK_READER: &str = "native-hook";

/// The row a session's own `ah agent notifications` records its presence under.
pub const MONITOR_READER: &str = "monitor";

/// The row that keeps the furthest event the session's own monitor has ever
/// written out; it outlives the monitor's exit.
pub const MONITOR_DELIVERED_READER: &str = "monitor-delivered";

/// What a TUI injection's batch skips (its peek's `floors`) and what refuses
/// its claim once it has moved past the batch's start (`competing`): the
/// session's own monitor's deliveries, the Active Proxy note's and the hook's.
/// The tier record gives a session one of the note, the hook and TUI
/// injection, so within one launch only the monitor's matters; the others
/// keep a tier change between two launches of one session from repeating an
/// event.
pub const TUI_INJECT_FLOORS: [&str; 3] =
    [MONITOR_DELIVERED_READER, PROXY_INJECT_READER, HOOK_READER];

/// What the idle backstop's batch skips (ANC-AREQ7, "Every channel has an
/// idle backstop"): what the Active Proxy note or the hook delivered, which
/// reached the agent. Not the monitor's deliveries: a monitor whose harness
/// cannot wake the agent writes them where an idle agent does not read.
pub const TUI_BACKSTOP_FLOORS: [&str; 2] = [PROXY_INJECT_READER, HOOK_READER];

/// What the Active Proxy note's batch skips: the session's own monitor's
/// deliveries and TUI injection's, for the same reason.
pub const PROXY_INJECT_FLOORS: [&str; 2] = [MONITOR_DELIVERED_READER, TUI_INJECT_READER];

/// What the hook's drain skips: what the Active Proxy note and TUI injection
/// delivered. A session has either the hook or one of them, so this matters
/// only across two launches of one session whose tier changed (a resumed
/// Codex that gained its verified hook after TUI injection served it). The
/// hook keeps its own position beside the session's own monitor's, as it did
/// before these readers existed (`specs/Agent-Notification-Channel.md`
/// § "Hook-mediated delivery").
pub const HOOK_FLOORS: [&str; 2] = [PROXY_INJECT_READER, TUI_INJECT_READER];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reader_name_is_distinct() {
        let names = [
            HOOK_READER,
            MONITOR_READER,
            MONITOR_DELIVERED_READER,
            PROXY_INJECT_READER,
            TUI_INJECT_READER,
        ];
        for (index, name) in names.iter().enumerate() {
            assert!(
                !names[index + 1..].contains(name),
                "{name} names two readers"
            );
        }
        assert!(!TUI_INJECT_FLOORS.contains(&TUI_INJECT_READER));
        assert!(!PROXY_INJECT_FLOORS.contains(&PROXY_INJECT_READER));
        assert!(!HOOK_FLOORS.contains(&HOOK_READER));
    }
}
