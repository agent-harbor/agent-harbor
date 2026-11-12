// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's process-tree feed of the activity record (LU-M5,
//! Live-Upgrades.md § Generic signals): which classes the tree observes for a
//! session, and the task that lists the command-tree supervisor's descendants
//! once a second and sends what changed.
//!
//! The rules are in `ah_agent_activity::ProcessTreeObserver`; this module owns
//! only when they apply and how often they run.

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use tokio::sync::mpsc;

/// How the session's process tree feeds its activity record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TreeFeed {
    /// Nothing lists the tree: the passthrough recorder (no command-tree
    /// supervisor), or a platform without a reader.
    None,
    /// The tree is listed. `relay` is the session's relay binary when the
    /// agent's commands run under it (the shim is injected and the session
    /// has the takeover transport); without relays a running tool cannot be
    /// seen.
    Listed { relay: Option<String> },
}

impl TreeFeed {
    /// The feed of a recording under the supervisor `supervisor` (if it has
    /// one), whose commands run under the relay binary `relay` (if they do).
    pub(crate) fn for_recording(supervisor: Option<u32>, relay: Option<String>) -> Self {
        if cfg!(target_os = "linux") && supervisor.is_some() {
            Self::Listed { relay }
        } else {
            Self::None
        }
    }
}

/// The classes the process tree feeds for a session.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeClasses {
    pub(crate) tool_executions: bool,
    pub(crate) background: bool,
}

/// The classes the recorder observes for `agent_software`, and which of them
/// the tree feeds: the declaration's classes, limited to what something
/// feeds. A declared `tool_executions` needs the tree with relays, or Claude
/// Code's transcript ledger (`ledger`), which then owns both classes: what the
/// ledger reads decides Claude Code's session state
/// (Session-Activity-States.md), and a relay it does not know of must not hold
/// it. For another agent the tree feeds `background` (the supervisor's adopted
/// children) only where the declaration observes it. An agent the spec does
/// not name observes nothing, so its checkpoint is never reached on a guess.
/// `hook_sub_agents` is whether the recorder receives the agent's sub-agent
/// hooks (the passthrough recorder does; the native one refuses them).
///
/// These are the classes a recording starts with. Where the ledger runs, that
/// is none: the recorder makes the ledger's classes known once its watcher
/// follows the agent's main transcript, so a launch whose transcript the
/// watcher never takes publishes them unobservable rather than empty.
pub(crate) fn activity_observability(
    agent_software: Option<&str>,
    tree: &TreeFeed,
    ledger: bool,
    hook_sub_agents: bool,
) -> (ah_agent_activity::Observability, TreeClasses) {
    let declaration = agent_software.and_then(ah_agent_activity::declaration_for_software);
    let Some(declaration) = declaration else {
        return (
            ah_agent_activity::Observability::none(),
            TreeClasses::default(),
        );
    };
    let (listed, relays) = match tree {
        TreeFeed::None => (false, false),
        TreeFeed::Listed { relay } => (true, relay.is_some()),
    };
    // Where the ledger runs it owns both classes: a relayed shell an MCP server
    // keeps running, or a command the ledger already saw end, must not hold
    // Claude Code's session state. Elsewhere the tree adds `background` only
    // where the declaration observes it, since it sees only the processes the
    // supervisor adopted, not background work that stays the agent's child.
    let classes = TreeClasses {
        tool_executions: declaration.observability.tool_executions && relays && !ledger,
        background: declaration.observability.background && listed && !ledger,
    };
    let mut observability = declaration.observability;
    // Sub-agents come from the transcript ledger or from the agent's own hooks
    // (the passthrough recorder forwards them); without either, nothing ever
    // reports one, so reading the class as empty would open a checkpoint under
    // a running sub-agent. It is unobservable instead (OD-19 (c)).
    observability.sub_agents = observability.sub_agents && (ledger || hook_sub_agents);
    observability.tool_executions = classes.tool_executions;
    observability.background = classes.background;
    // The ledger's classes are known only once the watcher follows the
    // agent's main transcript (`Signal::ClassesObserved`), never because the
    // ledger runs: a transcript the watcher cannot take or follow leaves them
    // unobservable for the whole session (OD-19 (c)). The hooks still feed
    // the turn.
    if ledger {
        observability = ah_agent_activity::Observability::none();
    }
    (observability, classes)
}

/// Lists the descendants of `supervisor` once a second and sends the signals
/// of the `classes` the tree feeds; the others are dropped, so the tree never
/// turns a class it does not observe into a known one (a tracker's class
/// becomes known with its first signal). The task ends when the supervisor is
/// gone or the receiver is dropped; the recorder aborts it when it ends.
#[cfg(target_os = "linux")]
pub(crate) fn spawn_observer(
    supervisor: u32,
    relay: Option<String>,
    classes: TreeClasses,
    signals: mpsc::UnboundedSender<Vec<ah_agent_activity::Signal>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut observer = ah_agent_activity::ProcessTreeObserver::new(supervisor);
        let mut tick = tokio::time::interval(LISTING_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if signals.is_closed() {
                break;
            }
            let relay = relay.clone();
            let listing = tokio::task::spawn_blocking(move || {
                ah_agent_activity::list_descendants(supervisor, relay.as_deref())
            })
            .await;
            let Ok(Some(listing)) = listing else {
                break;
            };
            let changed: Vec<_> = observer
                .observe(&listing)
                .into_iter()
                .filter(|signal| fed_class(signal, classes))
                .collect();
            if !changed.is_empty() && signals.send(changed).is_err() {
                break;
            }
        }
    })
}

/// How often the tree is listed: the record's resolution for tools and
/// background work, well inside the 5 s quiet period of a checkpoint.
#[cfg(target_os = "linux")]
const LISTING_INTERVAL: Duration = Duration::from_secs(1);

/// Whether `signal` belongs to a class the tree feeds.
#[cfg(target_os = "linux")]
fn fed_class(signal: &ah_agent_activity::Signal, classes: TreeClasses) -> bool {
    use ah_agent_activity::Signal;
    match signal {
        Signal::ToolStarted { .. } | Signal::ToolFinished { .. } => classes.tool_executions,
        Signal::BackgroundStarted { .. } | Signal::BackgroundEnded { .. } => classes.background,
        _ => false,
    }
}

/// Aborts the tree task when the recording ends, so it never lists a tree
/// whose supervisor pid was reused.
#[cfg(target_os = "linux")]
pub(crate) struct AbortOnDrop(pub(crate) Option<tokio::task::JoinHandle<()>>);

#[cfg(target_os = "linux")]
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_relay() -> TreeFeed {
        TreeFeed::Listed {
            relay: Some("/bin/ah-command-relay".to_string()),
        }
    }

    /// A declared `tool_executions` is observed only where relays run: a
    /// codex, grok or opencode session without them cannot see a running
    /// tool, so the class is unobservable and blocks the checkpoint
    /// (Live-Upgrades.md § Generic signals, amended in LU-M5).
    #[test]
    fn declared_tool_executions_need_relays() {
        for agent in ["codex", "grok", "opencode"] {
            let (without_tree, _) =
                activity_observability(Some(agent), &TreeFeed::None, false, false);
            assert!(!without_tree.tool_executions, "{agent}: nothing feeds it");
            let (without_relays, classes) = activity_observability(
                Some(agent),
                &TreeFeed::Listed { relay: None },
                false,
                false,
            );
            assert!(!without_relays.tool_executions, "{agent}: no relay to see");
            assert!(!classes.tool_executions);
            let (with_relays, classes) =
                activity_observability(Some(agent), &with_relay(), false, false);
            assert!(with_relays.tool_executions, "{agent}: the relays feed it");
            assert!(classes.tool_executions);
        }
    }

    /// An agent whose declaration does not observe tool executions (agy, whose
    /// commands are not relayed) stays unobservable even with relays, and an
    /// agent the spec does not name observes nothing through the tree.
    #[test]
    fn an_undeclared_class_stays_unobservable() {
        let (agy, classes) = activity_observability(Some("agy"), &with_relay(), false, false);
        assert!(!agy.tool_executions);
        assert!(!classes.tool_executions);
        let (unknown, classes) =
            activity_observability(Some("gemini"), &with_relay(), false, false);
        assert_eq!(unknown, ah_agent_activity::Observability::none());
        assert_eq!(classes, TreeClasses::default());
    }

    /// Claude Code without its ledger and without the sub-agent hooks (the
    /// native recorder with no session watcher) cannot see a sub-agent, so the
    /// class blocks the checkpoint rather than read as empty.
    #[test]
    fn sub_agents_need_the_ledger_or_the_hooks() {
        let (no_feed, _) = activity_observability(Some("claude"), &with_relay(), false, false);
        assert!(!no_feed.sub_agents, "nothing would report a sub-agent");
        let (hooks, _) = activity_observability(Some("claude"), &with_relay(), false, true);
        assert!(hooks.sub_agents, "the passthrough recorder's hooks feed it");
        let (ledger, _) = activity_observability(Some("claude"), &with_relay(), true, false);
        assert!(
            !ledger.sub_agents,
            "the ledger reads them, once the watcher follows the main transcript"
        );
    }

    /// Where the ledger runs, a recording starts with its classes
    /// unobservable, with or without the sub-agent hooks: they become known
    /// only once the watcher follows the agent's main transcript, never
    /// because the ledger is running. A launch whose transcript the watcher
    /// never forwards (a resumed one left in its pre-spawn baseline) must not
    /// publish zero background work (issue 2026-11-11, ledger-sourced
    /// sessions report no background work their screens show).
    #[test]
    fn the_ledger_classes_start_unobservable() {
        for hook_sub_agents in [false, true] {
            let (claude, classes) =
                activity_observability(Some("claude"), &with_relay(), true, hook_sub_agents);
            assert_eq!(
                claude,
                ah_agent_activity::Observability::none(),
                "hooks {hook_sub_agents}: nothing is known before the ledger reads"
            );
            assert_eq!(classes, TreeClasses::default(), "the tree feeds neither");
        }
    }

    /// Claude Code's ledger owns both classes: the tree feeds neither, even with
    /// relays. The tree adds no `background` an agent's declaration does not
    /// observe (agy's stays its own child).
    #[test]
    fn the_ledger_owns_claude_codes_classes() {
        let (_, classes) = activity_observability(Some("claude"), &with_relay(), true, false);
        assert_eq!(classes, TreeClasses::default(), "the tree feeds neither");
        let (agy, classes) =
            activity_observability(Some("agy"), &TreeFeed::Listed { relay: None }, false, false);
        assert!(!agy.background && !classes.background);
    }
}
