// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The contract between the session launcher and the LLM API proxy for
//! Shared Agent Configuration's **proxy delivery**
//! (`specs/Shared-Agent-Configuration/Proxy-Delivery.md`; SAC-AREQ7 to
//! SAC-AREQ10, milestone SAC-M16).
//!
//! `ah agent start` resolves one [`ProxyDeliverySpec`] per launch whose
//! translator plan reached the proxy step for some value, and hands it to the
//! proxy the agent's model traffic passes, as the monitor bootstrap's spec is
//! handed over (`specs/Agent-Notification-Channel.md` § "Proxy first-response
//! monitor bootstrap"): the transparent-capture wrapper takes it as
//! `llm-api-proxy raw-tls-mitm-launch --agent-config-delivery <json>`. A
//! launch with no such value has no spec, and the proxy edits nothing.
//!
//! The one edit implemented so far is Antigravity CLI's experiment flag
//! (§ "Antigravity CLI's experiment flag", SAC-AREQ8): the proxy turns
//! [`ANTIGRAVITY_RULE_FLAG`] on in the `listExperiments` answer it relays,
//! because agy loads its rules and instruction files only under it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Antigravity CLI's experiment flag that gates its rules and instruction
/// files (`AGENTS.md`, `~/.gemini/AGENTS.md`, `~/.gemini/config/rules/`,
/// `.agents/rules/`; measured on agy 1.5.18, `specs/Scenario-Format.md`
/// § "Antigravity CLI's experiment flags"). The only flag the proxy ever
/// changes.
pub const ANTIGRAVITY_RULE_FLAG: &str = "enable-customization-kind-rule";

/// The tool execution id of every session event of the proxy delivery: an
/// `info` (or, for a delivery that may not reach the agent, `warn`) `log`
/// event (Proxy-Delivery.md § "Ledger, report and events").
pub const PROXY_DELIVERY_EVENT_ID: &str = "ah-agent-config-proxy";

/// The `kind` of the synthesized-turn ledger record of an experiment-flag
/// edit (Proxy-Delivery.md § "Antigravity CLI's experiment flag").
pub const LEDGER_KIND_EXPERIMENT_FLAG: &str = "experiment-flag";

/// One session's proxy delivery, resolved by the launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyDeliverySpec {
    /// The Agent Harbor session the delivery belongs to: named in the ledger
    /// and the session events.
    pub session_id: String,
    /// The synthesized-turn ledger the proxy records each edit in before it
    /// delivers it. `None`: the capture directory's
    /// [`SYNTHESIZED_TURN_LEDGER_FILE`](crate::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<PathBuf>,
    /// The session's task manager socket, which the session events go to.
    /// `None`: the events are only logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_socket: Option<PathBuf>,
    /// Antigravity CLI's experiment-flag edit, when the launch delivers
    /// something agy loads only under [`ANTIGRAVITY_RULE_FLAG`]. `None`: the
    /// `listExperiments` answer is relayed unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiment_flag: Option<ExperimentFlagEdit>,
}

/// Antigravity CLI's experiment-flag edit (SAC-AREQ8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperimentFlagEdit {
    /// The launch report keys of the values agy loads only under the flag
    /// (`agent-config.instructions.agents-md`, a rule's or an instruction
    /// value's key): why the flag is turned on, named in the warning event
    /// when the edit cannot be made.
    pub values: Vec<String>,
}

impl ProxyDeliverySpec {
    /// Whether the spec asks the proxy for anything.
    pub fn is_empty(&self) -> bool {
        self.experiment_flag.is_none()
    }

    /// Refuse a spec the proxy cannot act on: no session, a relative ledger
    /// or event socket, or a flag edit that names no value.
    pub fn validate(&self) -> Result<(), String> {
        if self.session_id.trim().is_empty() {
            return Err("the proxy delivery spec names no session".to_string());
        }
        for (what, path) in [
            ("ledger", self.ledger.as_ref()),
            ("event socket", self.event_socket.as_ref()),
        ] {
            if let Some(path) = path.filter(|path| !path.is_absolute()) {
                return Err(format!(
                    "the proxy delivery spec's {what} {} is not an absolute path",
                    path.display()
                ));
            }
        }
        if let Some(edit) = &self.experiment_flag {
            if edit.values.is_empty() {
                return Err(
                    "the proxy delivery spec's experiment-flag edit names no value".to_string(),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ProxyDeliverySpec {
        ProxyDeliverySpec {
            session_id: "session-1".to_string(),
            ledger: None,
            event_socket: None,
            experiment_flag: Some(ExperimentFlagEdit {
                values: vec!["agent-config.instructions.agents-md".to_string()],
            }),
        }
    }

    #[test]
    fn a_spec_round_trips_and_omits_what_it_does_not_carry() {
        let json = serde_json::to_string(&spec()).unwrap();
        assert!(!json.contains("ledger"), "{json}");
        assert!(!json.contains("event_socket"), "{json}");
        assert_eq!(
            serde_json::from_str::<ProxyDeliverySpec>(&json).unwrap(),
            spec()
        );
        let bare: ProxyDeliverySpec = serde_json::from_str(r#"{"session_id":"s"}"#).unwrap();
        assert!(bare.is_empty());
        assert!(!spec().is_empty());
    }

    #[test]
    fn validation_refuses_what_the_proxy_cannot_act_on() {
        assert_eq!(spec().validate(), Ok(()));
        let mut no_session = spec();
        no_session.session_id = " ".to_string();
        assert!(no_session.validate().is_err());
        let mut relative = spec();
        relative.ledger = Some(PathBuf::from("synthesized-turns.jsonl"));
        assert!(relative.validate().unwrap_err().contains("ledger"));
        let mut socket = spec();
        socket.event_socket = Some(PathBuf::from("tm.sock"));
        assert!(socket.validate().unwrap_err().contains("event socket"));
        let mut no_value = spec();
        no_value.experiment_flag = Some(ExperimentFlagEdit { values: Vec::new() });
        assert!(no_value.validate().is_err());
    }
}
