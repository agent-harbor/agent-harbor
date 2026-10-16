// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The notification capability of each agent, pinned to the agent versions
//! it was verified against.
//!
//! [`notification_capability`] answers, for an agent at a reported version:
//! which delivery tier of `specs/Agent-Notification-Channel.md` § "Tiers" the
//! session can use, and why. It follows the version-pinning discipline of
//! [`crate::agent_compaction::capability`] and of
//! `specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md`: a
//! claim about a third-party agent's behaviour holds for the versions it was
//! checked against, and **a version outside that range degrades** — the tier
//! is not used and the session falls back — rather than assuming the claim
//! still holds. Failing closed costs a missed notification; failing open would
//! install a hook whose output contract was never confirmed for that version,
//! which at best is ignored and at worst is parsed as something else (Codex
//! rejects the whole hook output on one unknown field; Gemini CLI treats
//! unparseable output as a `systemMessage` or a block decision).
//!
//! ## What this record holds, and what it will hold
//!
//! Milestone M4 adds the `native-hook` tier ([`HookTier`]). Milestone M9 adds
//! the agent's background stream-watching tool (the `native-stream` tier the
//! proxy's first-response monitor bootstrap needs) as further fields of
//! [`NotificationCapability`], and [`NotificationCapability::delivery_tier`]
//! gains that tier ahead of `native-hook`; nothing here needs restructuring
//! for it. Agents are keyed by [`AgentType`]'s snake-case name, the same key
//! [`crate::agent_compaction::capability::agent_key`] produces, so the two
//! records agree about which agent a row describes.

use std::fmt;

use serde::{Deserialize, Serialize};

use ah_core::AgentType;

use super::hook::HookFormat;

/// The key Cline is recorded under. Cline has no [`AgentType`] variant (Agent
/// Harbor does not launch it); a caller names it as
/// `AgentType::Unknown("cline".into())` or through
/// [`notification_capability_for_key`].
pub const CLINE_AGENT_KEY: &str = "cline";

/// One agent's hook contract and the version range it was verified against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedHookContract {
    /// The agent key ([`AgentType`]'s snake-case name, or [`CLINE_AGENT_KEY`]).
    pub agent: &'static str,
    /// The hook contract.
    pub format: HookFormat,
    /// The lowest verified version, inclusive.
    pub first: &'static str,
    /// The highest verified version, inclusive.
    pub last: &'static str,
    /// What the claim was checked against, so a reviewer bumping the range
    /// knows what to re-check.
    pub evidence: &'static str,
}

/// The hook contracts of `specs/Agent-Notification-Channel.md` § "Survey
/// results", each with the versions it was verified against.
///
/// A range is bounded by versions that were each checked, and is only as wide
/// as the evidence: widening it is a re-verification against the new version's
/// source (the files named in [`super::hook`]'s per-agent docs), not an edit
/// of this table alone.
pub const VERIFIED_VERSIONS: &[VerifiedHookContract] = &[
    VerifiedHookContract {
        agent: "codex",
        format: HookFormat::Codex,
        first: "0.162.1",
        last: "0.162.1",
        evidence: "codex-rs hooks engine read at commit 6b991972c5 (hooks/src/schema.rs, \
                   hooks/src/events/post_tool_use.rs, user_prompt_submit.rs, \
                   core/src/hook_runtime.rs record_additional_contexts); the codex-cli 0.162.1 \
                   binary the dev shell ships carries the same `hookSpecificOutput` wire and \
                   `hooks.additional_context` fragment",
    },
    VerifiedHookContract {
        agent: "gemini",
        format: HookFormat::Gemini,
        first: "0.64.0",
        last: "0.66.0-nightly.20261013.g204db94ae",
        evidence: "packages/core/src/core/coreToolHookTriggers.ts (AfterTool additionalContext \
                   appended to the tool result inside <hook_context>) and \
                   packages/core/src/hooks/types.ts at 0.66.0-nightly.20261013 (commit \
                   21976e977); the same code is in the 0.64.0 bundle the dev shell ships",
    },
    VerifiedHookContract {
        agent: CLINE_AGENT_KEY,
        format: HookFormat::Cline,
        first: "3.0.71",
        last: "3.0.71",
        evidence: "sdk/packages/core/src/hooks/subprocess.ts (output schema), \
                   hook-file-hooks.ts (PostToolUse discovery and payload) and \
                   sdk/packages/agents/src/agent-runtime.ts (<hook_context> injection) at \
                   @cline/cli 3.0.71 (commit 23791b9323)",
    },
];

/// The delivery tiers of `specs/Agent-Notification-Channel.md` § "Tiers", in
/// the order the spec lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationTier {
    /// The agent tails `ah agent monitor` continuously.
    NativeStream,
    /// An Agent-Harbor-installed hook drains the queue at the agent's next
    /// tool call or model step.
    NativeHook,
    /// A typed agent API injects immediately into a running turn.
    InjectMidTurn,
    /// The Active Proxy adds a note to the next upstream response.
    ProxyInject,
    /// Agent Harbor's TUI automation types at the agent's next turn boundary.
    InjectNextTurn,
    /// Not delivered to the agent; human sinks only.
    None,
}

impl NotificationTier {
    /// The spec's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeStream => "native-stream",
            Self::NativeHook => "native-hook",
            Self::InjectMidTurn => "inject-mid-turn",
            Self::ProxyInject => "proxy-inject",
            Self::InjectNextTurn => "inject-next-turn",
            Self::None => "none",
        }
    }
}

impl fmt::Display for NotificationTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether, and how, the `native-hook` tier applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HookTier {
    /// The agent's reported version is inside the verified range: the hook is
    /// installed and drains the queue in `format`.
    Verified {
        /// The contract the hook speaks.
        format: HookFormat,
        /// The verified range, inclusive.
        verified_first: String,
        /// The verified range, inclusive.
        verified_last: String,
    },
    /// The agent has a known hook contract, but the reported version is not
    /// one it was verified for (outside the range, unparseable, or not
    /// reported at all). The hook is **not** installed.
    Unverified {
        /// The contract that was verified for other versions.
        format: HookFormat,
        /// What the agent reported, verbatim.
        reported_version: Option<String>,
        /// The verified range, inclusive.
        verified_first: String,
        /// The verified range, inclusive.
        verified_last: String,
        /// Why the reported version does not qualify.
        reason: String,
    },
    /// No hook contract is known for this agent.
    Absent,
}

/// The notification capability of one agent at one reported version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationCapability {
    /// The agent key.
    pub agent: String,
    /// The version the agent reported, verbatim, if it reported one.
    pub reported_version: Option<String>,
    /// The `native-hook` tier.
    pub hook: HookTier,
}

impl NotificationCapability {
    /// The hook contract to install, only when it was verified for this
    /// version.
    pub fn verified_hook(&self) -> Option<HookFormat> {
        match &self.hook {
            HookTier::Verified { format, .. } => Some(*format),
            _ => None,
        }
    }

    /// Why the hook tier is not used, for a log line; `None` when it is.
    pub fn hook_degradation(&self) -> Option<String> {
        match &self.hook {
            HookTier::Verified { .. } => None,
            HookTier::Unverified { reason, .. } => Some(reason.clone()),
            HookTier::Absent => Some(format!("no hook contract is known for {}", self.agent)),
        }
    }

    /// The tier a session of this agent is delivered through.
    ///
    /// A verified hook is `native-hook`. Otherwise the spec's fallback
    /// applies (§ "Survey results"): `proxy-inject` when the agent's traffic
    /// passes the Active Proxy, and `none` — human sinks only — when it does
    /// not.
    pub fn delivery_tier(&self, proxied: bool) -> NotificationTier {
        if self.verified_hook().is_some() {
            NotificationTier::NativeHook
        } else if proxied {
            NotificationTier::ProxyInject
        } else {
            NotificationTier::None
        }
    }
}

/// The notification capability of `agent` at `reported_version`.
pub fn notification_capability(
    agent: &AgentType,
    reported_version: Option<&str>,
) -> NotificationCapability {
    notification_capability_for_key(
        &crate::agent_compaction::capability::agent_key(agent),
        reported_version,
    )
}

/// [`notification_capability`] by agent key, for agents without an
/// [`AgentType`] variant (Cline).
pub fn notification_capability_for_key(
    agent: &str,
    reported_version: Option<&str>,
) -> NotificationCapability {
    let hook = match VERIFIED_VERSIONS.iter().find(|row| row.agent == agent) {
        None => HookTier::Absent,
        Some(row) => match qualifies(row, reported_version) {
            Ok(()) => HookTier::Verified {
                format: row.format,
                verified_first: row.first.to_string(),
                verified_last: row.last.to_string(),
            },
            Err(reason) => HookTier::Unverified {
                format: row.format,
                reported_version: reported_version.map(str::to_string),
                verified_first: row.first.to_string(),
                verified_last: row.last.to_string(),
                reason,
            },
        },
    };
    NotificationCapability {
        agent: agent.to_string(),
        reported_version: reported_version.map(str::to_string),
        hook,
    }
}

/// Whether `reported` lies inside `row`'s verified range; the error is a
/// sentence saying why not.
fn qualifies(row: &VerifiedHookContract, reported: Option<&str>) -> Result<(), String> {
    let range = format!("{}..={}", row.first, row.last);
    let Some(raw) = reported else {
        return Err(format!(
            "{} reported no version, and its {} hook contract is verified only for {range}",
            row.agent,
            row.format.as_str()
        ));
    };
    let Some(version) = parse_agent_version(raw) else {
        return Err(format!(
            "{} reported version {raw:?}, which is not a version this record can compare \
             against the verified range {range}",
            row.agent
        ));
    };
    let (Some(first), Some(last)) = (
        parse_agent_version(row.first),
        parse_agent_version(row.last),
    ) else {
        // A malformed table row is a bug in this file; refusing is the safe
        // answer, and the unit tests below parse every row.
        return Err(format!(
            "the verified range {range} for {} does not parse",
            row.agent
        ));
    };
    if version < first || version > last {
        return Err(format!(
            "{} {version} is outside the verified range {range} of its {} hook contract",
            row.agent,
            row.format.as_str()
        ));
    }
    Ok(())
}

/// Parse an agent's reported version: the first whitespace-separated token
/// that is a SemVer version once a leading `v` is dropped (`codex-cli 0.162.1`,
/// `v3.0.71`, `0.66.0-nightly.20261013.g204db94ae`). Build metadata is
/// ignored, as SemVer precedence ignores it.
pub(crate) fn parse_agent_version(raw: &str) -> Option<semver::Version> {
    raw.split_whitespace().find_map(|token| {
        let token = token.trim_start_matches('v');
        let mut version = semver::Version::parse(token).ok()?;
        version.build = semver::BuildMetadata::EMPTY;
        Some(version)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_verified_range_parses_and_is_ordered() {
        for row in VERIFIED_VERSIONS {
            let first = parse_agent_version(row.first).expect("first parses");
            let last = parse_agent_version(row.last).expect("last parses");
            assert!(first <= last, "{}: {} > {}", row.agent, row.first, row.last);
            assert_eq!(row.format.agent_key(), row.agent);
        }
    }

    #[test]
    fn versions_are_read_out_of_version_banners() {
        assert_eq!(
            parse_agent_version("codex-cli 0.162.1"),
            Some(semver::Version::new(0, 162, 1))
        );
        assert_eq!(
            parse_agent_version("v3.0.71"),
            Some(semver::Version::new(3, 0, 71))
        );
        assert_eq!(parse_agent_version("0.64"), None);
        assert_eq!(parse_agent_version(""), None);
    }

    #[test]
    fn a_nightly_sorts_below_its_release() {
        let capability = notification_capability(&AgentType::Gemini, Some("0.66.0"));
        assert!(
            matches!(capability.hook, HookTier::Unverified { .. }),
            "0.66.0 is above the verified 0.66.0 nightly: {capability:?}"
        );
        let capability = notification_capability(&AgentType::Gemini, Some("0.65.2"));
        assert_eq!(capability.verified_hook(), Some(HookFormat::Gemini));
    }

    #[test]
    fn agents_without_a_contract_have_no_hook_tier() {
        let claude = notification_capability(&AgentType::ClaudeCode, Some("2.1.272"));
        assert_eq!(claude.hook, HookTier::Absent);
        assert_eq!(claude.delivery_tier(false), NotificationTier::None);
        assert_eq!(claude.delivery_tier(true), NotificationTier::ProxyInject);
        let cline = notification_capability(&AgentType::Unknown("cline".into()), Some("3.0.71"));
        assert_eq!(cline.verified_hook(), Some(HookFormat::Cline));
    }
}
