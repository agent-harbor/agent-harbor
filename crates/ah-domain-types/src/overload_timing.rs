// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The contract between the session launcher, the recorder and the LLM API
//! proxy for **how long the proxy may hold an agent's request on a provider
//! overload** (HD-AREQ6 and HD-AREQ7, `specs/Halt-Discovery.md` § "The proxy
//! gives up before the agent does").
//!
//! The proxy's overload hold must end before the agent's own timer would
//! end the request. Which timers an agent runs, and for how long, is a
//! version-pinned claim about a third-party agent, measured against the real
//! binary. It is recorded once, in the agent capability record
//! (`ah_agents::overload_timing`), and the launcher — which knows the agent
//! and probes its version — resolves it into one [`AgentOverloadTimingSpec`]
//! per session and hands it to the proxy (`raw-tls-mitm-launch
//! --agent-overload-timing`), the way it hands over the monitor bootstrap
//! ([`crate::monitor_bootstrap`]). The proxy therefore never keeps its own
//! copy of the record; it re-checks only what can change per connection:
//! the version the requesting agent names in its `User-Agent`. A version
//! outside the record's verified range **degrades** to the proxy's
//! configured (conservative) deadline rather than assuming the
//! measurement still holds.
//!
//! The module also names the environment variable through which a recorder
//! that resumes a stopped session declares the cap on one turn's total
//! overload hold ([`OVERLOAD_MAX_TURN_HOLD_ENV`]).

use serde::{Deserialize, Serialize};

use crate::agent_version::{check_version_in_range, user_agent_product_version};

/// The environment variable a recorder that resumes sessions stopped by a
/// provider overload (`ah agent record`, interactive or `--headless`)
/// exports to the command it records: the cap on one agent turn's total
/// overload hold, in whole milliseconds (`[anti_halting.overload_resume]
/// max_hold`, HD-AREQ7). The capture proxy that command starts reads it
/// when no `--overload-max-turn-hold-ms` is given. A recorder that cannot
/// resume a session (the headless passthrough recorder), or whose resume is
/// off (`max_attempts = 0`), declares nothing: a turn the cap ended would
/// then stay stopped, so the proxy holds it as it did before the cap.
pub const OVERLOAD_MAX_TURN_HOLD_ENV: &str = "AH_OVERLOAD_MAX_TURN_HOLD_MS";

/// One session's agent overload timing, resolved by the launcher from the
/// agent's capability record and handed to the proxy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentOverloadTimingSpec {
    /// The agent's capability-record key (`codex`).
    pub agent: String,
    /// The version the launcher probed, which the record verified.
    pub agent_version: String,
    /// The record row's verified range, inclusive. The proxy re-checks the
    /// version each connection's `User-Agent` names against it.
    pub verified_first: String,
    /// See [`Self::verified_first`].
    pub verified_last: String,
    /// The `User-Agent` product tokens that name the agent and its version.
    /// Codex names its originator there: `codex_cli_rs`, `codex_exec` under
    /// `codex exec`, `codex-tui` in its interactive TUI.
    pub user_agent_products: Vec<String>,
    /// The agent's stream-idle timer, ms: how long it waits for the next
    /// event of a stream it reads before it abandons the request. `0` when
    /// the agent runs no such timer.
    pub stream_idle_ms: u64,
}

impl AgentOverloadTimingSpec {
    /// Check the fields a proxy relies on, once, when it receives the spec:
    /// no blank text, at least one product token, and a verified range that
    /// parses and is not reversed.
    ///
    /// # Errors
    ///
    /// A sentence naming the first field that is unusable.
    pub fn validate(&self) -> Result<(), String> {
        for (field, value) in [
            ("agent", &self.agent),
            ("agent_version", &self.agent_version),
            ("verified_first", &self.verified_first),
            ("verified_last", &self.verified_last),
        ] {
            if value.trim().is_empty() || value.trim() != value {
                return Err(format!(
                    "agent overload timing spec field `{field}` is empty or padded"
                ));
            }
        }
        if self.user_agent_products.is_empty()
            || self
                .user_agent_products
                .iter()
                .any(|product| product.is_empty() || product.contains(['/', ' ']))
        {
            return Err(
                "agent overload timing spec names no usable User-Agent product token".to_string(),
            );
        }
        let first = crate::agent_version::parse_agent_version(&self.verified_first);
        check_version_in_range(
            &first.ok_or_else(|| {
                format!(
                    "agent overload timing spec has an unusable verified range {}..={}",
                    self.verified_first, self.verified_last
                )
            })?,
            &self.verified_first,
            &self.verified_last,
        )
        .map_err(|reason| format!("agent overload timing spec range: {reason}"))
    }

    /// The agent's stream-idle timer for a connection whose `User-Agent` is
    /// `user_agent`, or why the record does not apply to it: the header is
    /// missing, names none of [`Self::user_agent_products`] with a version,
    /// or names a version outside the verified range. The caller then keeps
    /// its configured deadline (fail closed).
    ///
    /// # Errors
    ///
    /// The reason the record does not apply, as a sentence.
    pub fn stream_idle_ms_for(&self, user_agent: Option<&str>) -> Result<u64, String> {
        let Some(user_agent) = user_agent else {
            return Err("the connection carries no User-Agent".to_string());
        };
        let Some(version) = self
            .user_agent_products
            .iter()
            .find_map(|product| user_agent_product_version(user_agent, product))
        else {
            return Err(format!(
                "the User-Agent `{user_agent}` names none of {} with a version",
                self.user_agent_products.join(", ")
            ));
        };
        check_version_in_range(&version, &self.verified_first, &self.verified_last)?;
        Ok(self.stream_idle_ms)
    }
}

#[cfg(test)]
mod tests {
    //! The spec's own rules, on plain values. No mocks.

    use super::*;

    fn codex_0_154() -> AgentOverloadTimingSpec {
        AgentOverloadTimingSpec {
            agent: "codex".to_string(),
            agent_version: "0.154.0".to_string(),
            verified_first: "0.154.0".to_string(),
            verified_last: "0.154.0".to_string(),
            user_agent_products: vec![
                "codex_cli_rs".to_string(),
                "codex_exec".to_string(),
                "codex-tui".to_string(),
            ],
            stream_idle_ms: 120_000,
        }
    }

    /// A version the record verified gets the record's timer, whichever of
    /// Codex's originators names it.
    #[test]
    fn a_verified_version_gets_the_recorded_timer() {
        let spec = codex_0_154();
        for user_agent in [
            "codex_exec/0.154.0 (NixOS 26.5.0; x86_64) xterm-256color",
            "codex-tui/0.154.0 (NixOS 26.5.0; x86_64) xterm-256color (codex-tui; 0.154.0)",
            "codex_cli_rs/0.154.0 (Mac OS 15.3.0; arm64) iterm",
        ] {
            assert_eq!(
                spec.stream_idle_ms_for(Some(user_agent)),
                Ok(120_000),
                "{user_agent}"
            );
        }
    }

    /// Any other version, a missing header or an unknown product degrades,
    /// saying why.
    #[test]
    fn an_unverified_version_degrades_with_a_reason() {
        let spec = codex_0_154();
        let outside = spec
            .stream_idle_ms_for(Some("codex_exec/0.167.1 (NixOS 26.5.0; x86_64)"))
            .expect_err("0.167.1 is not in this row");
        assert!(outside.contains("outside the verified range"), "{outside}");
        assert!(spec.stream_idle_ms_for(None).is_err());
        let other = spec
            .stream_idle_ms_for(Some("claude-cli/2.1.272 (external, cli)"))
            .expect_err("not Codex");
        assert!(other.contains("names none of"), "{other}");
        assert!(spec.stream_idle_ms_for(Some("codex_exec/garbage")).is_err());
    }

    /// The fields a proxy relies on are checked once.
    #[test]
    fn validate_refuses_unusable_specs() {
        assert_eq!(codex_0_154().validate(), Ok(()));
        let reversed = AgentOverloadTimingSpec {
            verified_first: "0.167.1".to_string(),
            verified_last: "0.154.0".to_string(),
            ..codex_0_154()
        };
        assert!(reversed.validate().is_err());
        let blank = AgentOverloadTimingSpec {
            agent: " ".to_string(),
            ..codex_0_154()
        };
        assert!(blank.validate().is_err());
        let no_product = AgentOverloadTimingSpec {
            user_agent_products: Vec::new(),
            ..codex_0_154()
        };
        assert!(no_product.validate().is_err());
        let unparsable = AgentOverloadTimingSpec {
            verified_last: "latest".to_string(),
            ..codex_0_154()
        };
        assert!(unparsable.validate().is_err());
    }
}
