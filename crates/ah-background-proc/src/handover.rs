// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handing a taken-over command **to a person** and back
//! (`ah agent ask-user`, `specs/Agent-Anti-Halting.md` → AAH-AREQ5 and §
//! "Interactive Process Background Management" → "Handing a command to a
//! person").
//!
//! A taken-over (`auto_background`) command normally belongs to the agent,
//! and the manager's watchdog terminates it after
//! `[anti_halting.interactive_background] timeout` without interaction. When
//! the agent (or the watchdog's fallback routing) hands it to a person, the
//! command becomes an `interactive_command` inbox item and its deadline is
//! **suspended**: a person answering a password prompt is not an agent that
//! forgot the command. Handing it back makes it the agent's again with the
//! **full** timeout counted from the hand-back.
//!
//! This module holds the data of that state and its transitions:
//!
//! - [`HandoverItem`] — what the inbox item needs, captured at hand-over;
//!   it names the hand-over by session, command and millisecond, never by an
//!   inbox item id (the inbox assigns that id, see [`HandoverItem`]);
//! - [`HandoverError`] / [`HandoverRefusal`] — why a hand-over or hand-back
//!   was refused, each reason distinct so `ah agent ask-user` can map it to
//!   its own exit status and message;
//! - [`HandoverTransition`] — what the manager reports to its owner (the
//!   recorder) when a command is handed over, handed back, or ends while it
//!   is with a person, through the observer installed with
//!   [`BackgroundProcessManager::set_handover_observer`](crate::BackgroundProcessManager::set_handover_observer).
//!
//! Every item the manager opens is closed by exactly one
//! [`HandoverTransition::HandedBack`] or [`HandoverTransition::Ended`], so a
//! consumer that turns transitions into inbox events never leaves an item
//! open for a command that is no longer with a person.

#![cfg(unix)]

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// How many trailing screen lines the item quotes as the command's last
/// output: enough to show a prompt and the lines that explain it, few enough
/// to stay a card's worth.
pub const LAST_OUTPUT_LINES: usize = 10;

/// The longest `--reason` kept, in characters. The reason is the card's first
/// line, so a longer one is cut rather than refused.
pub const MAX_REASON_CHARS: usize = 300;

/// The reason an item gets when the agent gave none and the command printed
/// nothing to quote.
pub const NO_OUTPUT_REASON: &str = "The agent asked for a person";

/// The reason of an item the agent did not open: the watchdog handed the
/// command to a person itself (the fallback routing of AAH-AREQ5, ICH1 D3).
pub const FALLBACK_REASON: &str = "The agent did not hand it over";

/// How long the watchdog keeps a command with a person whose tree it found
/// gone open for its exit to be reported, when the owner reports exits
/// ([`BackgroundProcessManager::with_exit_reports`](crate::BackgroundProcessManager::with_exit_reports)).
///
/// The keeper that reaps a relayed command does so a moment after the
/// command's last process leaves the tree, and sends its wait status after
/// that; closing the item on the first tick that finds the tree gone would
/// report the end with no status.
pub const EXIT_REPORT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How a taken-over command's root process ended: the two outcomes of a
/// wait status, which are told apart (an exit code is not a signal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandExit {
    /// It exited with this code.
    Code(i32),
    /// This signal killed it.
    Signal(i32),
}

impl CommandExit {
    /// Read a raw `waitpid` status: an exit code, or the signal that killed
    /// the process. `None` for a status that is neither (stopped, continued).
    #[must_use]
    pub fn from_wait_status(status: i32) -> Option<Self> {
        if libc::WIFEXITED(status) {
            Some(Self::Code(libc::WEXITSTATUS(status)))
        } else if libc::WIFSIGNALED(status) {
            Some(Self::Signal(libc::WTERMSIG(status)))
        } else {
            None
        }
    }

    /// The exit code, when it exited with one.
    #[must_use]
    pub fn code(self) -> Option<i32> {
        match self {
            Self::Code(code) => Some(code),
            Self::Signal(_) => None,
        }
    }

    /// The signal that killed it, when one did.
    #[must_use]
    pub fn signal(self) -> Option<i32> {
        match self {
            Self::Signal(signal) => Some(signal),
            Self::Code(_) => None,
        }
    }

    /// The signal's name (`SIGTERM`), when one killed it and this platform
    /// names that number.
    #[must_use]
    pub fn signal_name(self) -> Option<&'static str> {
        let signal = self.signal()?;
        nix::sys::signal::Signal::try_from(signal)
            .ok()
            .map(nix::sys::signal::Signal::as_str)
    }
}

/// What a **secret prompt** contains, lower case; the prompt line is matched
/// ignoring case (`specs/Agent-Anti-Halting.md` § "Handing a command to a
/// person", "Routing without the agent").
pub const SECRET_PROMPT_PATTERNS: [&str; 5] = [
    "password:",
    "passphrase",
    "verification code",
    "are you sure you want to continue connecting",
    "[sudo] password for",
];

/// The longest the agent is given to hand a command showing a secret prompt
/// over itself, with its own `--reason`, before the watchdog does. It is half
/// the command's timeout when that is shorter ([`secret_prompt_grace`]).
pub const MAX_SECRET_PROMPT_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether `prompt` — the last non-empty line of a command's screen, the line
/// it waits on — asks for a secret or a trust confirmation
/// ([`SECRET_PROMPT_PATTERNS`], ignoring case).
#[must_use]
pub fn is_secret_prompt(prompt: &str) -> bool {
    let prompt = prompt.to_lowercase();
    SECRET_PROMPT_PATTERNS.iter().any(|pattern| prompt.contains(pattern))
}

/// How long a secret prompt waits for the agent before the watchdog hands
/// the command to a person: half of `timeout`, at most
/// [`MAX_SECRET_PROMPT_GRACE`].
#[must_use]
pub fn secret_prompt_grace(timeout: std::time::Duration) -> std::time::Duration {
    (timeout / 2).min(MAX_SECRET_PROMPT_GRACE)
}

/// What the `interactive_command` inbox item carries, captured when the
/// command was handed to a person
/// (`specs/REST-Service/API.md` § Inbox, `command {id, commandLine,
/// classification, reason, lastOutput, pty}`; the PTY stream reference is the
/// REST layer's to add).
///
/// It carries no inbox item id. The inbox gives the item its id when it
/// folds the `command_handed_to_person` event, and that id is not always
/// `<session_id>@<handed_over_at_ms>`: when that millisecond already names
/// another item of the session (its own wait, or another item beside it), the
/// inbox takes the next free one (`specs/Inbox-Prioritization.md` § Inbox
/// Items). So a hand-over is named here, in the control answers and by `ah
/// agent ask-user` by [`Self::session_id`], [`Self::command_id`] and
/// [`Self::handed_over_at_ms`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoverItem {
    /// The session the command belongs to.
    pub session_id: String,
    /// The command id the `[AH-ANTI-HALT]` block printed (`cmd-…`).
    pub command_id: String,
    /// The command line, as the monitor described it. Written by the agent,
    /// not by Agent Harbor: a renderer treats it as data.
    pub command_line: String,
    /// The hang classification the takeover was made under (`interactive`,
    /// …), when the owner recorded one
    /// ([`BackgroundProcessManager::set_classification`](crate::BackgroundProcessManager::set_classification)).
    pub classification: Option<String>,
    /// Why a person is needed, one line: the agent's `--reason`, else the
    /// command's last output line, else [`NO_OUTPUT_REASON`].
    pub reason: String,
    /// The last [`LAST_OUTPUT_LINES`] non-empty lines of the command's screen
    /// at hand-over, top to bottom. Printed by the process itself: data, not
    /// instructions.
    pub last_output: Vec<String>,
    /// When the command was handed over, in milliseconds since the Unix
    /// epoch (the item's `enteredAt`, the event's `ts`).
    ///
    /// One session can hand several commands to a person, so the manager
    /// never gives two hand-overs the same millisecond: one that falls in the
    /// millisecond of the previous one (or before it, the clock having been
    /// set back) takes the next millisecond instead (`next_handover_ms`).
    /// A second hand-over of the same command after a hand-back is a new one,
    /// at a new time.
    pub handed_over_at_ms: u64,
}

/// What the manager reports to its owner about a command with a person.
///
/// Every [`Self::HandedOver`] is followed, for the same item, by exactly one
/// of the other two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoverTransition {
    /// The command was handed to a person; its deadline is suspended.
    HandedOver {
        /// The new inbox item.
        item: HandoverItem,
    },
    /// The person handed the command back to the agent; its deadline runs
    /// again, from the full timeout.
    HandedBack {
        /// The item that closed.
        item: HandoverItem,
        /// The last screen lines at the hand-back, as
        /// [`HandoverItem::last_output`]: what the person left on it.
        last_output: Vec<String>,
        /// When, in milliseconds since the Unix epoch.
        at_ms: u64,
    },
    /// The command ended while it was with a person: it exited by itself, or
    /// its tree was terminated (`kill`, removal, session end).
    Ended {
        /// The item that closed.
        item: HandoverItem,
        /// How the command's root ended, when the manager knows it: its owner
        /// recorded it ([`BackgroundProcessManager::record_exit`](crate::BackgroundProcessManager::record_exit),
        /// or an exit code through
        /// [`BackgroundProcessManager::update_status`](crate::BackgroundProcessManager::update_status)).
        /// `None` when the tree was found gone with nothing recorded (past
        /// [`EXIT_REPORT_GRACE`] for an owner that reports exits), or was
        /// terminated.
        exit: Option<CommandExit>,
        /// Whether Agent Harbor terminated the tree (`kill`, removal,
        /// session end) rather than it exiting by itself.
        terminated: bool,
        /// The last screen lines at the end, as [`HandoverItem::last_output`].
        last_output: Vec<String>,
        /// When, in milliseconds since the Unix epoch.
        at_ms: u64,
    },
}

impl HandoverTransition {
    /// The item this transition is about.
    #[must_use]
    pub fn item(&self) -> &HandoverItem {
        match self {
            Self::HandedOver { item }
            | Self::HandedBack { item, .. }
            | Self::Ended { item, .. } => item,
        }
    }
}

/// The owner's hook on [`HandoverTransition`]s. It is called synchronously
/// from the manager's own methods, on the thread that owns the manager (the
/// recorder's monitor task), so it should hand the transition on (a channel
/// send) rather than do I/O itself.
pub type HandoverObserver = Box<dyn FnMut(HandoverTransition) + Send>;

/// Why a hand-over or hand-back was refused, as a stable code for the wire:
/// `ah agent ask-user` maps each to its own exit status and message
/// (`specs/CLI/server.md` → `ah agent ask-user`, EXIT STATUS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoverRefusal {
    /// No background process of this session has the id.
    Unknown,
    /// The id is a prefix of more than one.
    Ambiguous,
    /// The command has ended.
    Ended,
    /// The command has no pseudo-terminal a person could type into: it was
    /// taken over without a terminal or on pipes (whose prompts cannot reach
    /// `/dev/tty`, and which have no PTY stream for the card), or it is not a
    /// taken-over command at all.
    NoTerminal,
    /// The command is already with a person (`ask-user`).
    AlreadyWithPerson,
    /// The command is not with a person (`hand-back`, and a person's keys or
    /// kill).
    NotWithPerson,
}

/// Why [`BackgroundProcessManager::ask_user`](crate::BackgroundProcessManager::ask_user)
/// or [`BackgroundProcessManager::hand_back`](crate::BackgroundProcessManager::hand_back)
/// refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HandoverError {
    /// See [`HandoverRefusal::Unknown`].
    #[error("no background process of this session has the id {0:?}")]
    Unknown(String),
    /// See [`HandoverRefusal::Ambiguous`].
    #[error("{0:?} is a prefix of more than one background process of this session")]
    Ambiguous(String),
    /// See [`HandoverRefusal::Ended`].
    #[error("background process {0} has ended; there is nothing left to hand to a person")]
    Ended(String),
    /// See [`HandoverRefusal::NoTerminal`].
    #[error(
        "background process {0} has no pseudo-terminal a person could type into (it was taken \
         over without one, or on pipes)"
    )]
    NoTerminal(String),
    /// See [`HandoverRefusal::AlreadyWithPerson`].
    #[error(
        "background process {id} of session {session_id} is already with a person, since \
         {handed_over_at_ms} (milliseconds since the Unix epoch)"
    )]
    AlreadyWithPerson {
        /// The command id.
        id: String,
        /// The session it belongs to.
        session_id: String,
        /// When it was handed over ([`HandoverItem::handed_over_at_ms`]).
        handed_over_at_ms: u64,
    },
    /// See [`HandoverRefusal::NotWithPerson`].
    #[error(
        "background process {0} is not with a person: it is the agent's, so there is nothing to \
         hand back, and a person's keys or kill do not reach it"
    )]
    NotWithPerson(String),
}

impl HandoverError {
    /// The wire code of this refusal.
    #[must_use]
    pub fn refusal(&self) -> HandoverRefusal {
        match self {
            Self::Unknown(_) => HandoverRefusal::Unknown,
            Self::Ambiguous(_) => HandoverRefusal::Ambiguous,
            Self::Ended(_) => HandoverRefusal::Ended,
            Self::NoTerminal(_) => HandoverRefusal::NoTerminal,
            Self::AlreadyWithPerson { .. } => HandoverRefusal::AlreadyWithPerson,
            Self::NotWithPerson(_) => HandoverRefusal::NotWithPerson,
        }
    }
}

/// The item's reason: the agent's, cut to one line of at most
/// [`MAX_REASON_CHARS`], else the last non-empty output line, else
/// [`NO_OUTPUT_REASON`].
#[must_use]
pub(crate) fn item_reason(given: Option<&str>, last_output: &[String]) -> String {
    let given = given
        .and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
        .map(|line| line.chars().filter(|c| !c.is_control()).take(MAX_REASON_CHARS).collect());
    let from_output = || {
        last_output
            .iter()
            .rev()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .map(|line| line.chars().filter(|c| !c.is_control()).take(MAX_REASON_CHARS).collect())
    };
    given
        .filter(|reason: &String| !reason.is_empty())
        .or_else(from_output)
        .unwrap_or_else(|| NO_OUTPUT_REASON.to_string())
}

/// Now, in milliseconds since the Unix epoch (0 for a clock before it).
#[must_use]
pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    })
}

/// The millisecond a hand-over made at `now_ms` is recorded at, given the
/// one the previous hand-over of the same manager was recorded at (`None`
/// before the first): `now_ms`, or the millisecond after `previous` when
/// `now_ms` is not later than it. Strictly increasing, so no two hand-overs
/// of one session share a millisecond.
#[must_use]
pub(crate) fn next_handover_ms(previous: Option<u64>, now_ms: u64) -> u64 {
    match previous {
        Some(previous) if now_ms <= previous => previous.saturating_add(1),
        _ => now_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_is_the_agents_one_line_else_the_last_output_line() {
        let output = vec![
            "Fetching".to_string(),
            "[sudo] password for x: ".to_string(),
        ];
        assert_eq!(
            item_reason(
                Some("  npm asks for the package name \nsecond line"),
                &output
            ),
            "npm asks for the package name"
        );
        assert_eq!(
            item_reason(None, &output),
            "[sudo] password for x:",
            "default: the last output line"
        );
        assert_eq!(
            item_reason(Some(" \n \t"), &output),
            "[sudo] password for x:",
            "a blank reason is no reason"
        );
        assert_eq!(item_reason(None, &[]), NO_OUTPUT_REASON);
        assert_eq!(
            item_reason(Some(&"x".repeat(1000)), &[]).chars().count(),
            MAX_REASON_CHARS
        );
        assert_eq!(
            item_reason(Some("a\u{1b}[31mb"), &[]),
            "a[31mb",
            "no terminal escape reaches the card"
        );
    }

    #[test]
    fn a_secret_prompt_is_matched_ignoring_case() {
        for prompt in [
            "[sudo] password for x:",
            "Password:",
            "Enter passphrase for key '/home/x/.ssh/id_ed25519':",
            "Verification code:",
            "Are you sure you want to continue connecting (yes/no/[fingerprint])?",
            "PASSWORD: ",
        ] {
            assert!(is_secret_prompt(prompt), "{prompt:?}");
        }
        for prompt in ["Continue? [y/N]", "password changed", "Name:", ""] {
            assert!(!is_secret_prompt(prompt), "{prompt:?}");
        }
        assert_eq!(
            secret_prompt_grace(std::time::Duration::from_secs(300)),
            MAX_SECRET_PROMPT_GRACE
        );
        assert_eq!(
            secret_prompt_grace(std::time::Duration::from_secs(3)),
            std::time::Duration::from_millis(1500)
        );
    }

    #[test]
    fn hand_overs_in_the_same_millisecond_get_distinct_times() {
        assert_eq!(next_handover_ms(None, 1_000), 1_000);
        assert_eq!(next_handover_ms(Some(999), 1_000), 1_000);
        // The same millisecond, and a clock set back: the next one.
        assert_eq!(next_handover_ms(Some(1_000), 1_000), 1_001);
        assert_eq!(next_handover_ms(Some(1_001), 1_000), 1_002);
    }

    #[test]
    fn every_error_has_its_own_refusal_code() {
        let codes: std::collections::HashSet<HandoverRefusal> = [
            HandoverError::Unknown("c".into()),
            HandoverError::Ambiguous("c".into()),
            HandoverError::Ended("c".into()),
            HandoverError::NoTerminal("c".into()),
            HandoverError::AlreadyWithPerson {
                id: "c".into(),
                session_id: "s".into(),
                handed_over_at_ms: 1,
            },
            HandoverError::NotWithPerson("c".into()),
        ]
        .iter()
        .map(HandoverError::refusal)
        .collect();
        assert_eq!(codes.len(), 6);
        assert_eq!(
            serde_json::to_string(&HandoverRefusal::AlreadyWithPerson).ok().as_deref(),
            Some("\"already_with_person\"")
        );
    }

    /// A hand-over later than the previous one is recorded at its own time,
    /// not one millisecond after the previous one: only a clash (the same or
    /// an earlier millisecond) is moved past it. The other test's later case
    /// is the millisecond right after the previous one, where both readings
    /// agree.
    #[test]
    fn a_later_hand_over_keeps_its_own_time() {
        assert_eq!(next_handover_ms(Some(500), 1_000), 1_000);
        assert_eq!(next_handover_ms(Some(1_000), 60_000), 60_000);
    }
}
