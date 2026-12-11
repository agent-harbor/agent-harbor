// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The overload timing of each agent: the timers and re-sends an agent runs
//! while the LLM API proxy holds its request on a provider overload, pinned
//! to the agent versions they were **measured** against (HD-AREQ6 and
//! HD-AREQ7, `specs/Halt-Discovery.md` § "The proxy gives up before the
//! agent does").
//!
//! It follows the version-pinning discipline of
//! [`crate::notification_capability::capability`] and
//! [`crate::agent_compaction::capability`]: a claim about a third-party
//! agent's behaviour holds for the versions it was checked against, and **a
//! version outside that range degrades** — the proxy keeps its configured,
//! conservative deadline — rather than assuming the measurement still holds.
//! Each row is a measurement of the real binary, never a value read from
//! documentation, and a new version gets a row by being measured
//! (`crates/llm-api-proxy/tests/codex_overload_absorption.rs`, the `codex_*`
//! timeout tests with `AH_CODEX_TIMEOUTS_AT_DEFAULTS=1`).
//!
//! The proxy reads one fact of a row, the stream-idle timer, through the
//! [`AgentOverloadTimingSpec`] the launcher resolves for the session
//! ([`overload_timing_spec`]); the other facts are what the per-turn cap of
//! HD-AREQ7 and the hand-off were designed against, kept beside it so a
//! re-measurement updates them together.
//!
//! Agents are keyed by [`AgentType`]'s snake-case name, the key
//! [`crate::agent_compaction::capability::agent_key`] produces.

use ah_core::AgentType;
use ah_domain_types::agent_version::{check_version_in_range, parse_agent_version};
use ah_domain_types::overload_timing::AgentOverloadTimingSpec;

/// One agent's overload timing, measured at its defaults for the versions
/// `first..=last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedOverloadTiming {
    /// The agent key ([`AgentType`]'s snake-case name).
    pub agent: &'static str,
    /// The lowest measured version, inclusive.
    pub first: &'static str,
    /// The highest measured version, inclusive.
    pub last: &'static str,
    /// The `User-Agent` product tokens that name the agent and its version
    /// in its requests.
    pub user_agent_products: &'static [&'static str],
    /// How long the agent waits for the next event of a stream it reads
    /// (before the first event, or after output), ms. The proxy's hold on
    /// a transport where this timer runs ends a margin before it.
    pub stream_idle_ms: u64,
    /// How long the agent waits for an HTTP response's headers, ms; `None`
    /// when it waits without a timeout.
    pub response_headers_timeout_ms: Option<u64>,
    /// How long the agent waits for the `101` answering a WebSocket upgrade,
    /// ms.
    pub websocket_connect_timeout_ms: u64,
    /// How many times the agent re-sends a request whose stream failed
    /// (`stream_max_retries`).
    pub stream_max_retries: u32,
    /// How many times, within each stream attempt, the agent re-sends a
    /// request the proxy answered with its retryable hand-off
    /// (`request_max_retries`).
    pub request_max_retries: u32,
    /// The requests one turn sends over HTTP when every one of them is
    /// handed back: each re-send opens a fresh proxy budget.
    pub handoff_resends_per_turn: u32,
    /// Whether the agent waits out the hand-off's `Retry-After` before it
    /// re-sends.
    pub honours_retry_after: bool,
    /// What the row was measured with, so a reviewer adding a version knows
    /// what to re-run.
    pub evidence: &'static str,
}

/// The `User-Agent` products Codex names itself with: its originator,
/// `codex_cli_rs` by default, `codex_exec` under `codex exec` and
/// `codex-tui` in its interactive TUI (measured on 0.154.0 and 0.167.1).
pub const CODEX_USER_AGENT_PRODUCTS: &[&str] = &["codex_cli_rs", "codex_exec", "codex-tui"];

/// The measurements both rows share.
const CODEX_EVIDENCE: &str = "measured on gpu-server-002 (Linux x86_64), 2026-12-02, at Codex's \
     defaults (AH_CODEX_TIMEOUTS_AT_DEFAULTS=1): \
     crates/llm-api-proxy/tests/codex_overload_absorption.rs \
     codex_stream_idle_timeout_* (300.0 s, 5 stream retries), \
     codex_waits_for_http_response_headers_without_a_timeout (998 s on 0.154.0, 996 s on \
     0.167.1, no timeout), codex_websocket_upgrade_timeout_then_http_fallback (15.0 s), \
     codex_resends_a_retryable_handoff_thirty_times (30 requests; Retry-After ignored on \
     0.154.0, waited out on 0.167.1); specs/Halt-Discovery.md § \"The proxy gives up before \
     the agent does\"";

/// The overload timing of `specs/Halt-Discovery.md` § "The proxy gives up
/// before the agent does", one row per measured version range. 0.154.0 and
/// 0.167.1 are separate rows: the releases between them were not measured,
/// and they differ in their `Retry-After` handling.
pub const VERIFIED_OVERLOAD_TIMINGS: &[VerifiedOverloadTiming] = &[
    VerifiedOverloadTiming {
        agent: "codex",
        first: "0.154.0",
        last: "0.154.0",
        user_agent_products: CODEX_USER_AGENT_PRODUCTS,
        stream_idle_ms: 300_000,
        response_headers_timeout_ms: None,
        websocket_connect_timeout_ms: 15_000,
        stream_max_retries: 5,
        request_max_retries: 4,
        handoff_resends_per_turn: 30,
        honours_retry_after: false,
        evidence: CODEX_EVIDENCE,
    },
    VerifiedOverloadTiming {
        agent: "codex",
        first: "0.167.1",
        last: "0.167.1",
        user_agent_products: CODEX_USER_AGENT_PRODUCTS,
        stream_idle_ms: 300_000,
        response_headers_timeout_ms: None,
        websocket_connect_timeout_ms: 15_000,
        stream_max_retries: 5,
        request_max_retries: 4,
        handoff_resends_per_turn: 30,
        honours_retry_after: true,
        evidence: CODEX_EVIDENCE,
    },
];

/// The row of [`VERIFIED_OVERLOAD_TIMINGS`] that measured `agent` (a
/// capability-record key) at `reported_version` (its `--version` banner), or
/// why none applies: the agent has no row, its version was not reported or
/// does not parse, or no row's range holds it.
///
/// # Errors
///
/// The reason, as a sentence for the degradation log.
pub fn overload_timing_for_key(
    agent: &str,
    reported_version: Option<&str>,
) -> Result<&'static VerifiedOverloadTiming, String> {
    let rows: Vec<&VerifiedOverloadTiming> =
        VERIFIED_OVERLOAD_TIMINGS.iter().filter(|row| row.agent == agent).collect();
    if rows.is_empty() {
        return Err(format!("{agent}'s overload timing was never measured"));
    }
    let Some(reported) = reported_version else {
        return Err(format!("{agent} reported no version"));
    };
    let Some(version) = parse_agent_version(reported) else {
        return Err(format!("{agent}'s version `{reported}` does not parse"));
    };
    let mut reasons = Vec::new();
    for row in rows {
        match check_version_in_range(&version, row.first, row.last) {
            Ok(()) => return Ok(row),
            Err(reason) => reasons.push(reason),
        }
    }
    Err(format!(
        "{agent} {version}: its overload timing was not measured ({})",
        reasons.join("; ")
    ))
}

/// [`overload_timing_for_key`] for an [`AgentType`].
///
/// # Errors
///
/// As [`overload_timing_for_key`].
pub fn overload_timing(
    agent: &AgentType,
    reported_version: Option<&str>,
) -> Result<&'static VerifiedOverloadTiming, String> {
    overload_timing_for_key(
        &crate::agent_compaction::capability::agent_key(agent),
        reported_version,
    )
}

/// The [`AgentOverloadTimingSpec`] the launcher hands the proxy for a
/// session of `agent` (a capability-record key) at `reported_version`, or
/// why there is none (the proxy then keeps its configured deadline).
///
/// # Errors
///
/// As [`overload_timing_for_key`].
pub fn overload_timing_spec(
    agent: &str,
    reported_version: Option<&str>,
) -> Result<AgentOverloadTimingSpec, String> {
    let row = overload_timing_for_key(agent, reported_version)?;
    let version = reported_version
        .and_then(parse_agent_version)
        .map(|version| version.to_string())
        .unwrap_or_default();
    Ok(AgentOverloadTimingSpec {
        agent: row.agent.to_string(),
        agent_version: version,
        verified_first: row.first.to_string(),
        verified_last: row.last.to_string(),
        user_agent_products: row.user_agent_products.iter().map(|p| (*p).to_string()).collect(),
        stream_idle_ms: row.stream_idle_ms,
    })
}

#[cfg(test)]
mod tests {
    //! The record and its resolution, on the real table. No mocks.

    use super::*;

    /// The two measured Codex versions resolve to their own rows, with the
    /// facts the spec's table records.
    #[test]
    fn measured_codex_versions_resolve_to_their_rows() {
        let old = overload_timing(&AgentType::Codex, Some("codex-cli 0.154.0"))
            .expect("0.154.0 was measured");
        assert_eq!((old.first, old.last), ("0.154.0", "0.154.0"));
        assert_eq!(old.stream_idle_ms, 300_000);
        assert_eq!(old.response_headers_timeout_ms, None);
        assert_eq!(old.websocket_connect_timeout_ms, 15_000);
        assert_eq!(
            (
                old.stream_max_retries,
                old.request_max_retries,
                old.handoff_resends_per_turn
            ),
            (5, 4, 30)
        );
        assert!(!old.honours_retry_after, "0.154.0 ignores Retry-After");
        let new = overload_timing(&AgentType::Codex, Some("codex-cli 0.167.1"))
            .expect("0.167.1 was measured");
        assert_eq!((new.first, new.last), ("0.167.1", "0.167.1"));
        assert_eq!(new.stream_idle_ms, 300_000);
        assert!(new.honours_retry_after, "0.167.1 waits Retry-After out");
    }

    /// A version nobody measured, an unreported or unparsable one and an
    /// agent with no row all degrade, each saying why.
    #[test]
    fn unmeasured_versions_and_agents_degrade_with_a_reason() {
        for version in [
            "codex-cli 0.160.0",
            "codex-cli 0.153.9",
            "codex-cli 0.168.0",
        ] {
            let reason = overload_timing(&AgentType::Codex, Some(version))
                .expect_err("between, before and after the measured versions");
            assert!(reason.contains("not measured"), "{version}: {reason}");
        }
        assert!(
            overload_timing(&AgentType::Codex, None)
                .expect_err("no version")
                .contains("no version")
        );
        assert!(
            overload_timing(&AgentType::Codex, Some("codex-cli dev"))
                .expect_err("garbage")
                .contains("does not parse")
        );
        assert!(
            overload_timing(&AgentType::ClaudeCode, Some("2.1.272"))
                .expect_err("Claude Code has no row")
                .contains("never measured")
        );
    }

    /// The spec handed to the proxy carries the row's range, products and
    /// stream-idle timer, and the probed version; it validates.
    #[test]
    fn the_spec_carries_the_row() {
        let spec = overload_timing_spec("codex", Some("codex-cli 0.167.1")).expect("measured");
        assert_eq!(
            spec,
            AgentOverloadTimingSpec {
                agent: "codex".to_string(),
                agent_version: "0.167.1".to_string(),
                verified_first: "0.167.1".to_string(),
                verified_last: "0.167.1".to_string(),
                user_agent_products: vec![
                    "codex_cli_rs".to_string(),
                    "codex_exec".to_string(),
                    "codex-tui".to_string(),
                ],
                stream_idle_ms: 300_000,
            }
        );
        assert_eq!(spec.validate(), Ok(()));
        assert!(overload_timing_spec("codex", Some("0.160.0")).is_err());
    }

    /// Every row's range parses, is not reversed, and is keyed by an agent
    /// key; every row names its evidence.
    #[test]
    fn every_row_is_well_formed() {
        for row in VERIFIED_OVERLOAD_TIMINGS {
            let first = parse_agent_version(row.first).expect("first parses");
            check_version_in_range(&first, row.first, row.last).expect("range is ordered");
            assert_eq!(
                row.agent,
                crate::agent_compaction::capability::agent_key(&AgentType::Codex)
            );
            assert!(!row.evidence.is_empty() && !row.user_agent_products.is_empty());
        }
    }
}
