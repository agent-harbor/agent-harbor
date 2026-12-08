// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session prompt's notification section
//! (`specs/Agent-Notification-Channel.md` ANC-AREQ4 and § "The session
//! prompt's notification section").
//!
//! Every session `ah agent start` launches receives the `ah-lib` base prompt
//! (`super::prompt_assembly`), and with it one short section on how **this**
//! session receives Agent Harbor's messages. The section is chosen from the
//! delivery tier the launch actually armed — the monitor bootstrap
//! (`native-stream`), a verified notification hook (`native-hook`), the Active
//! Proxy note (`proxy-inject`) or a recorder that accepted TUI injection
//! (`inject-next-turn`, `inject-mid-turn`) — so it describes only the messages
//! the session will see. A session no reader reaches (`none`) gets no section.
//!
//! The section is a launch-time fragment, like the sub-session reporting
//! fragment (`crate::sub_session_reporting`), not part of the assembled
//! snapshot: the tier is resolved only after the launch has built its agent
//! configuration (it needs the agent's probed version, whether a proxy is in
//! the path and whether a recorder accepted injection), while assembly runs
//! once, during argument validation, and its system text is a function of the
//! configuration alone (`specs/Enabled-Practices.md` § "Prompt assembly"). A
//! server-assembled snapshot gets the same section, because the launcher that
//! delivers it resolves the tier.
//!
//! The section travels on the channel the system text travels on: appended to
//! the agent's own system prompt where it has one, else placed right after the
//! system text in the first user turn, else (an empty start) with the first
//! follow-up. A continuation of a first-turn agent already holds it in its
//! transcript.

use ah_agents::AgentLaunchConfig;
use ah_agents::notification_capability::NotificationTier;
use ah_domain_types::AgentSoftware;
use ah_domain_types::tui_inject::InjectionBoundary;
use ah_lib_loader::AhLib;
use ah_prompt_assembly::PromptSnapshot;
use ah_prompt_assembly::role::{RolePromptDelivery, SystemPromptMode};
use anyhow::Context as _;

/// The `ah-lib` category the sections live in, beside the other launch-time
/// fragments.
pub const NOTIFICATION_SECTION_CATEGORY: &str = "roles/fragments";

/// The most words one section may have, counted as whitespace-separated
/// tokens. Every word of the system prompt is sent with every request
/// (ANC-AREQ4's rationale), so the bound is held by
/// `test_every_notification_section_is_within_its_word_budget`.
pub const NOTIFICATION_SECTION_WORD_BUDGET: usize = 100;

/// The `ah-lib` asset of `tier`'s section, or `None` for `none`.
///
/// The two TUI-injection tiers share one section: both type the same
/// `<harness-*>` elements into the agent's input (ANC-AREQ5), and only where
/// in a turn they land differs.
#[must_use]
pub fn section_asset(tier: NotificationTier) -> Option<&'static str> {
    match tier {
        NotificationTier::NativeStream => Some("notifications-native-stream.md"),
        NotificationTier::NativeHook => Some("notifications-native-hook.md"),
        NotificationTier::ProxyInject => Some("notifications-proxy-inject.md"),
        NotificationTier::InjectNextTurn | NotificationTier::InjectMidTurn => {
            Some("notifications-tui-injection.md")
        }
        NotificationTier::None => None,
    }
}

/// Which notification readers a launch armed for its session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArmedReaders {
    /// The LLM API proxy starts `ah agent notifications` under the agent's verified
    /// stream-watching tool (`native-stream`).
    pub monitor_bootstrap: bool,
    /// A notification hook verified for the agent's version is installed
    /// (`native-hook`).
    pub verified_hook: bool,
    /// The Active Proxy note is handed to the session's proxy
    /// (`proxy-inject`, or `native-stream`'s fallback).
    pub proxy_note: bool,
    /// The recorder accepted a TUI-injection decision with this boundary.
    pub tui: Option<InjectionBoundary>,
}

impl ArmedReaders {
    /// The tier these readers deliver at.
    ///
    /// `native-stream` wins over the note it carries as its fallback, since
    /// the monitor is what the session reads once it attaches; the capability
    /// record never arms a hook together with either proxy reader, nor TUI
    /// injection together with any of them (`ah agent start` declines it for
    /// a proxied or hooked session).
    #[must_use]
    pub fn tier(self) -> NotificationTier {
        if self.monitor_bootstrap {
            NotificationTier::NativeStream
        } else if self.verified_hook {
            NotificationTier::NativeHook
        } else if self.proxy_note {
            NotificationTier::ProxyInject
        } else {
            match self.tui {
                Some(InjectionBoundary::NextTurn) => NotificationTier::InjectNextTurn,
                Some(InjectionBoundary::MidTurnSteer) => NotificationTier::InjectMidTurn,
                None => NotificationTier::None,
            }
        }
    }
}

/// `tier`'s section, loaded through the `ah-lib` overlay chain and trimmed, or
/// `None` for `none`.
///
/// # Errors
///
/// When the asset cannot be loaded or is empty: a session would then receive
/// messages its prompt does not explain, which is what ANC-AREQ4 exists to
/// prevent, so the launch is refused rather than started without it.
pub fn load_section(ah_lib: &AhLib, tier: NotificationTier) -> anyhow::Result<Option<String>> {
    let Some(asset) = section_asset(tier) else {
        return Ok(None);
    };
    let text = ah_lib.load_category_asset(NOTIFICATION_SECTION_CATEGORY, asset).with_context(
        || {
            format!(
                "loading the {tier} notification section ({NOTIFICATION_SECTION_CATEGORY}/{asset})"
            )
        },
    )?;
    let text = text.trim();
    anyhow::ensure!(
        !text.is_empty(),
        "the {tier} notification section ({NOTIFICATION_SECTION_CATEGORY}/{asset}) is empty, so \
         the session would receive messages its prompt does not explain"
    );
    Ok(Some(text.to_string()))
}

/// Where [`deliver_section`] put the section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionDelivery {
    /// Appended to the agent's own system prompt.
    SystemPrompt,
    /// Placed after the system text in the first user turn.
    FirstTurn,
    /// The launch has no initial turn: the section rides the first follow-up
    /// ([`insert_after_system_text`] over the follow-up preamble).
    FirstFollowUp,
    /// A continuation of a first-turn agent: the restored transcript holds the
    /// first turn it was delivered with.
    AlreadyInTranscript,
}

/// Put `section` on the channel `snapshot`'s system text travels on for
/// `agent` (with no snapshot, the channel `auto` would pick).
///
/// # Errors
///
/// A snapshot whose recorded delivery is unknown.
pub fn deliver_section(
    config: &mut AgentLaunchConfig,
    agent: AgentSoftware,
    snapshot: Option<&PromptSnapshot>,
    resuming: bool,
    section: &str,
) -> anyhow::Result<SectionDelivery> {
    let channel = match snapshot {
        Some(snapshot) => snapshot.delivery_for(agent)?,
        None => RolePromptDelivery::resolve(SystemPromptMode::Auto, agent),
    };
    if channel != RolePromptDelivery::Assembly {
        match config.system_prompt.as_mut() {
            Some(system) => {
                system.text = format!("{}\n\n{section}\n", system.text.trim_end());
            }
            None => {
                config.system_prompt = Some(ah_agents::traits::AgentSystemPrompt {
                    text: format!("{section}\n"),
                    append: true,
                });
            }
        }
        return Ok(SectionDelivery::SystemPrompt);
    }
    if resuming {
        return Ok(SectionDelivery::AlreadyInTranscript);
    }
    match config.prompt.as_mut() {
        Some(prompt) => {
            let system_text = snapshot.map_or("", |snapshot| snapshot.system_text.as_str());
            *prompt = insert_after_system_text(prompt, system_text, section);
            Ok(SectionDelivery::FirstTurn)
        }
        None => Ok(SectionDelivery::FirstFollowUp),
    }
}

/// `turn` with `section` placed right after the system text it carries, so
/// the section reads as the end of the system prompt and the task follows it;
/// in front of the turn when the turn does not carry the system text.
#[must_use]
pub fn insert_after_system_text(turn: &str, system_text: &str, section: &str) -> String {
    let system_text = system_text.trim_end();
    match (!system_text.is_empty()).then(|| turn.find(system_text)).flatten() {
        Some(start) => {
            let end = start + system_text.len();
            let rest = turn[end..].trim_start_matches(['\n', '\r']);
            if rest.is_empty() {
                format!("{}\n\n{section}", &turn[..end])
            } else {
                format!("{}\n\n{section}\n\n{rest}", &turn[..end])
            }
        }
        None if turn.trim().is_empty() => section.to_string(),
        None => format!("{section}\n\n{turn}"),
    }
}

/// The number of words in `text`, as the budget counts them.
#[must_use]
pub fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY_TIER: [NotificationTier; 6] = [
        NotificationTier::NativeStream,
        NotificationTier::NativeHook,
        NotificationTier::InjectMidTurn,
        NotificationTier::ProxyInject,
        NotificationTier::InjectNextTurn,
        NotificationTier::None,
    ];

    /// ANC-AREQ4's "a test bounds the section's length": every section the
    /// built-in `ah-lib` ships is within [`NOTIFICATION_SECTION_WORD_BUDGET`],
    /// loaded the way a launch loads it, and each tier but `none` has one.
    ///
    /// @tag ah-cli
    /// @tag notifications
    /// @tag unit
    #[test]
    fn test_every_notification_section_is_within_its_word_budget() {
        let ah_lib = AhLib::default();
        for tier in EVERY_TIER {
            let section = load_section(&ah_lib, tier).expect("the section loads");
            match tier {
                NotificationTier::None => {
                    assert_eq!(section, None, "a `none` session gets no section");
                }
                _ => {
                    let section = section.unwrap_or_else(|| panic!("{tier} has a section"));
                    let words = word_count(&section);
                    assert!(
                        words <= NOTIFICATION_SECTION_WORD_BUDGET,
                        "the {tier} section is {words} words, over the budget of \
                         {NOTIFICATION_SECTION_WORD_BUDGET}:\n{section}"
                    );
                }
            }
        }
    }

    /// Each armed reader selects its tier, and the note that rides along with
    /// the monitor bootstrap as its fallback does not make the session
    /// `proxy-inject`.
    ///
    /// @tag ah-cli
    /// @tag notifications
    /// @tag unit
    #[test]
    fn test_the_armed_readers_select_the_tier() {
        let none = ArmedReaders::default();
        assert_eq!(none.tier(), NotificationTier::None);
        let stream = ArmedReaders {
            monitor_bootstrap: true,
            proxy_note: true,
            ..none
        };
        assert_eq!(stream.tier(), NotificationTier::NativeStream);
        let note = ArmedReaders {
            proxy_note: true,
            ..none
        };
        assert_eq!(note.tier(), NotificationTier::ProxyInject);
        let hook = ArmedReaders {
            verified_hook: true,
            ..none
        };
        assert_eq!(hook.tier(), NotificationTier::NativeHook);
        let next = ArmedReaders {
            tui: Some(InjectionBoundary::NextTurn),
            ..none
        };
        assert_eq!(next.tier(), NotificationTier::InjectNextTurn);
        let steer = ArmedReaders {
            tui: Some(InjectionBoundary::MidTurnSteer),
            ..none
        };
        assert_eq!(steer.tier(), NotificationTier::InjectMidTurn);
    }

    /// The section follows the system text in a first turn that carries it,
    /// ahead of the task.
    ///
    /// @tag ah-cli
    /// @tag notifications
    /// @tag unit
    #[test]
    fn test_the_section_follows_the_system_text_in_the_first_turn() {
        assert_eq!(
            insert_after_system_text("BASE\n\nTASK", "BASE\n", "SECTION"),
            "BASE\n\nSECTION\n\nTASK"
        );
        // A fragment placed in front of the system text stays in front.
        assert_eq!(
            insert_after_system_text("REPORT\n\nBASE\n\nTASK", "BASE", "SECTION"),
            "REPORT\n\nBASE\n\nSECTION\n\nTASK"
        );
        assert_eq!(
            insert_after_system_text("TASK", "BASE", "SECTION"),
            "SECTION\n\nTASK"
        );
        assert_eq!(
            insert_after_system_text("BASE", "BASE", "SECTION"),
            "BASE\n\nSECTION"
        );
    }
}
