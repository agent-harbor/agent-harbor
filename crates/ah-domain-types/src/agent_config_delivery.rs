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
//! Two edits are carried:
//!
//! - **Antigravity CLI's experiment flag** (§ "Antigravity CLI's experiment
//!   flag", SAC-AREQ8): the proxy turns [`ANTIGRAVITY_RULE_FLAG`] on in the
//!   `listExperiments` answer it relays, because agy loads its rules and
//!   instruction files only under it ([`ExperimentFlagEdit`]).
//! - **The read injection** (§ "The read injection", SAC-AREQ9 and
//!   SAC-AREQ10): the proxy replaces the model's turn in a response with read
//!   tool calls of the files due, in the agent's own read-tool form, so each
//!   file reaches the model as the agent's own tool result
//!   ([`ReadInjection`]). SAC-M16 phase 2c implements the session-start
//!   trigger (the workspace's root `AGENTS.md` and its ancestors'); the
//!   directory and glob triggers of phase 2d have their place in
//!   [`ReadTrigger`] but are not implemented.

use std::collections::{BTreeMap, BTreeSet};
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

/// The `kind` of the synthesized-turn ledger record of a response whose
/// model turn was replaced by injected read calls (Proxy-Delivery.md
/// § "Ledger, report and events").
pub const LEDGER_KIND_READ_INJECTION: &str = "read-injection";

/// The value of the `x-agent-harbor-synthesized` response header
/// ([`crate::monitor_bootstrap::SYNTHESIZED_RESPONSE_HEADER`]) on a response
/// that carries injected read calls.
pub const SYNTHESIZED_READ_INJECTION: &str = "read-injection";

/// The reserved prefix of the id of every read call the proxy injects
/// (Proxy-Delivery.md § "The edited response", Added): a call id that
/// starts with it is Agent Harbor's, on every wire but Anthropic Messages.
pub const READ_INJECTION_ID_PREFIX: &str = "agentharbor_read_";

/// The reserved prefix of an injected read call's id on Anthropic Messages,
/// whose tool-use ids start with `toolu_` (`toolu_agentharbor_read_…`).
pub const ANTHROPIC_READ_INJECTION_ID_PREFIX: &str = "toolu_agentharbor_read_";

/// The placeholder for a file's absolute path in a [`ReadToolForm`]'s
/// templates (its `path_template` and `load_marker`).
pub const PATH_PLACEHOLDER: &str = "{path}";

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
    /// The read injection, when the launch's plan took the proxy step for a
    /// file the agent reads through its own read tool. `None`: no response's
    /// model turn is replaced. Absent in a spec written before SAC-M16 phase
    /// 2c, which therefore still parses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_injection: Option<ReadInjection>,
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

/// The read injection of one launch (Proxy-Delivery.md § "The read
/// injection"): the files due, the agent's read tool and how the agent's
/// conversations are told apart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadInjection {
    /// The agent's read tool, as its `proxy-read` capability record spells
    /// it (§ "The tool map").
    pub tool: ReadToolForm,
    /// How the proxy tells the agent's conversations apart (§ "Start and
    /// lifecycle", Which conversations). Only the in-memory latch against
    /// concurrent double injection is keyed by it: whether a file is due is
    /// decided from each request's own history.
    #[serde(default)]
    pub conversation: ConversationRule,
    /// The files, in injection order: the root `AGENTS.md` first, then (phase
    /// 2d) nested ones by depth, then rules by name (§ "The edited
    /// response", Added).
    pub values: Vec<ReadValue>,
}

/// An agent's read tool as the proxy injects a call of it (the
/// configuration facet's `proxy-read` record; `specs/Agent-Capability-Model.md`
/// § Configuration Facet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadToolForm {
    /// The tool's name as the agent declares it in a request (`Read`,
    /// `read_file`, `shell_command`).
    pub name: String,
    /// The argument the path goes in (`file_path`, `command`).
    pub path_argument: String,
    /// How the path is written into [`Self::path_argument`], with
    /// [`PATH_PLACEHOLDER`] for it. `None`: the argument is the absolute path
    /// itself. A template (Codex's `cat -- {path}`, which has no read tool)
    /// gets the path as one single-quoted POSIX shell word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_template: Option<String>,
    /// The tool's other required arguments and the values every injected
    /// call gives them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub other_arguments: BTreeMap<String, serde_json::Value>,
    /// The text the agent's own load of a file leaves in its history, with
    /// [`PATH_PLACEHOLDER`] for the absolute path (Claude Code's
    /// `Contents of {path}`). A file whose marker is in a request's history
    /// is present: the agent loaded it itself. `None`: only read calls count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_marker: Option<String>,
    /// The tools whose path arguments count as a touch of a path (phase 2d's
    /// directory and glob triggers; carried, not yet read).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touch_tools: Vec<TouchTool>,
}

/// A tool whose path argument counts as touching that path (§ "The tool
/// map"; read by phase 2d's triggers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchTool {
    /// The tool's name.
    pub name: String,
    /// The argument that names the path it touches.
    pub path_argument: String,
}

/// How the proxy tells one conversation of the agent from another
/// (Proxy-Delivery.md § "Start and lifecycle", Which conversations).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ConversationRule {
    /// The agent names no conversation: every request is in one.
    #[default]
    Unnamed,
    /// Request headers name it: `conversation` (Claude Code's
    /// `X-Claude-Code-Session-Id`, Codex's `session_id`) and, for a
    /// sub-agent's own conversation, `subagent` (Claude Code's
    /// `x-claude-code-agent-id`).
    Headers {
        /// The header naming the conversation.
        conversation: String,
        /// The header naming a sub-agent's conversation within it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<String>,
    },
    /// A field of the request body names it, at this JSON pointer
    /// (RFC 6901, <https://www.rfc-editor.org/rfc/rfc6901>).
    BodyField {
        /// The JSON pointer of the field.
        pointer: String,
    },
}

/// One file the proxy delivers through an injected read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadValue {
    /// The launch report key of the value
    /// (`agent-config.instructions.agents-md`, a rule's key): named in the
    /// ledger and the session events.
    pub key: String,
    /// The file's absolute path, which the injected call names.
    pub path: PathBuf,
    /// When its read is injected.
    pub trigger: ReadTrigger,
}

/// When a value's read is injected (Proxy-Delivery.md § "Triggers").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ReadTrigger {
    /// The workspace's root `AGENTS.md` and its ancestors': on the response
    /// to a request of the conversation that declares the read tool and in
    /// whose history the file is not present.
    SessionStart,
    /// A trigger this proxy does not know (one a later launcher added, such
    /// as phase 2d's directory and glob triggers): the value is never
    /// injected, and the proxy says so in a session event.
    #[serde(other)]
    Unknown,
}

impl ReadTrigger {
    /// The trigger as the session events and the launch report name it.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::SessionStart => "session start",
            Self::Unknown => "a trigger this proxy does not know",
        }
    }
}

impl ReadToolForm {
    /// The value of [`Self::path_argument`] in a call that reads `path`.
    pub fn path_argument_value(&self, path: &str) -> String {
        match &self.path_template {
            None => path.to_string(),
            Some(template) => template.replacen(PATH_PLACEHOLDER, &shell_quote(path), 1),
        }
    }

    /// The arguments of a call that reads `path`: the other required
    /// arguments, and the path argument.
    pub fn arguments(&self, path: &str) -> serde_json::Map<String, serde_json::Value> {
        let mut arguments: serde_json::Map<String, serde_json::Value> = self
            .other_arguments
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        arguments.insert(
            self.path_argument.clone(),
            serde_json::Value::String(self.path_argument_value(path)),
        );
        arguments
    }

    /// The load marker of `path`, when the record names one.
    pub fn load_marker_for(&self, path: &str) -> Option<String> {
        self.load_marker.as_ref().map(|marker| marker.replace(PATH_PLACEHOLDER, path))
    }

    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.path_argument.trim().is_empty() {
            return Err("the read injection's tool names no tool or path argument".to_string());
        }
        if let Some(template) = &self.path_template {
            if template.matches(PATH_PLACEHOLDER).count() != 1 {
                return Err(format!(
                    "the read injection's path template {template:?} must hold {PATH_PLACEHOLDER} \
                     exactly once"
                ));
            }
        }
        if let Some(marker) = &self.load_marker {
            if !marker.contains(PATH_PLACEHOLDER) {
                return Err(format!(
                    "the read injection's load marker {marker:?} does not name the path \
                     ({PATH_PLACEHOLDER})"
                ));
            }
        }
        if self.other_arguments.contains_key(&self.path_argument) {
            return Err(format!(
                "the read injection's other arguments include its path argument {}",
                self.path_argument
            ));
        }
        Ok(())
    }
}

/// `text` as one single-quoted POSIX shell word: every `'` closes the quote,
/// is escaped and reopens it (POSIX Shell Command Language § 2.2.3,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_02_02>).
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

impl ReadInjection {
    fn validate(&self) -> Result<(), String> {
        self.tool.validate()?;
        match &self.conversation {
            ConversationRule::Unnamed => {}
            ConversationRule::Headers {
                conversation,
                subagent,
            } => {
                if conversation.trim().is_empty()
                    || subagent.as_ref().is_some_and(|header| header.trim().is_empty())
                {
                    return Err(
                        "the read injection's conversation rule names an empty header".to_string(),
                    );
                }
            }
            ConversationRule::BodyField { pointer } => {
                if !pointer.starts_with('/') {
                    return Err(format!(
                        "the read injection's conversation pointer {pointer:?} is not a JSON \
                         pointer"
                    ));
                }
            }
        }
        if self.values.is_empty() {
            return Err("the read injection names no file".to_string());
        }
        let mut paths = BTreeSet::new();
        for value in &self.values {
            if value.key.trim().is_empty() {
                return Err(format!(
                    "the read injection's file {} names no report key",
                    value.path.display()
                ));
            }
            if !value.path.is_absolute() {
                return Err(format!(
                    "the read injection's file {} is not an absolute path",
                    value.path.display()
                ));
            }
            if !paths.insert(&value.path) {
                return Err(format!(
                    "the read injection names {} more than once",
                    value.path.display()
                ));
            }
        }
        Ok(())
    }
}

impl ProxyDeliverySpec {
    /// Whether the spec asks the proxy for anything.
    pub fn is_empty(&self) -> bool {
        self.experiment_flag.is_none() && self.read_injection.is_none()
    }

    /// Refuse a spec the proxy cannot act on: no session, a relative ledger
    /// or event socket, a flag edit that names no value, or a read injection
    /// with no tool, no file, a relative or repeated path, or a template
    /// without its path.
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
        if let Some(injection) = &self.read_injection {
            injection.validate()?;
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
            read_injection: None,
        }
    }

    fn claude_read() -> ReadInjection {
        ReadInjection {
            tool: ReadToolForm {
                name: "Read".to_string(),
                path_argument: "file_path".to_string(),
                path_template: None,
                other_arguments: BTreeMap::new(),
                load_marker: Some("Contents of {path}".to_string()),
                touch_tools: Vec::new(),
            },
            conversation: ConversationRule::Headers {
                conversation: "x-claude-code-session-id".to_string(),
                subagent: Some("x-claude-code-agent-id".to_string()),
            },
            values: vec![ReadValue {
                key: "agent-config.instructions.agents-md".to_string(),
                path: PathBuf::from("/ws/AGENTS.md"),
                trigger: ReadTrigger::SessionStart,
            }],
        }
    }

    #[test]
    fn a_spec_round_trips_and_omits_what_it_does_not_carry() {
        let json = serde_json::to_string(&spec()).unwrap();
        assert!(!json.contains("ledger"), "{json}");
        assert!(!json.contains("event_socket"), "{json}");
        assert!(!json.contains("read_injection"), "{json}");
        assert_eq!(
            serde_json::from_str::<ProxyDeliverySpec>(&json).unwrap(),
            spec()
        );
        let bare: ProxyDeliverySpec = serde_json::from_str(r#"{"session_id":"s"}"#).unwrap();
        assert!(bare.is_empty());
        assert!(!spec().is_empty());
    }

    /// SAC-M16 phase 2c: the read injection round-trips, and a spec of phase
    /// 2b (no `read_injection`) still parses. Falsifying mutation: drop
    /// `#[serde(default)]` from `read_injection` (the 2b spec no longer
    /// parses). Negative control: the 2b spec parsed has no read injection.
    #[test]
    fn a_read_injection_round_trips_and_a_2b_spec_still_parses() {
        let mut with_read = spec();
        with_read.experiment_flag = None;
        with_read.read_injection = Some(claude_read());
        assert!(!with_read.is_empty());
        let json = serde_json::to_string(&with_read).unwrap();
        assert!(json.contains(r#""kind":"session-start""#), "{json}");
        assert!(json.contains(r#""kind":"headers""#), "{json}");
        assert!(!json.contains("path_template"), "{json}");
        assert!(!json.contains("touch_tools"), "{json}");
        assert_eq!(
            serde_json::from_str::<ProxyDeliverySpec>(&json).unwrap(),
            with_read
        );
        let phase_2b: ProxyDeliverySpec = serde_json::from_str(
            r#"{"session_id":"s","experiment_flag":{"values":["agent-config.instructions.agents-md"]}}"#,
        )
        .unwrap();
        assert_eq!(phase_2b.read_injection, None);
    }

    /// A trigger a later launcher adds parses as `Unknown` rather than
    /// failing the whole spec, and a conversation rule left out reads as
    /// unnamed. Falsifying mutation: remove `#[serde(other)]` from
    /// `ReadTrigger::Unknown`.
    #[test]
    fn an_unknown_trigger_parses_and_the_conversation_defaults_to_unnamed() {
        let injection: ReadInjection = serde_json::from_str(
            r#"{"tool":{"name":"Read","path_argument":"file_path"},
                "values":[{"key":"k","path":"/ws/pkg/AGENTS.md","trigger":{"kind":"directory"}}]}"#,
        )
        .expect("an unknown trigger kind parses");
        assert_eq!(injection.values[0].trigger, ReadTrigger::Unknown);
        assert_eq!(injection.conversation, ConversationRule::Unnamed);
    }

    #[test]
    fn a_read_call_names_the_path_in_the_agents_form() {
        let mut tool = claude_read().tool;
        assert_eq!(
            serde_json::Value::Object(tool.arguments("/ws/AGENTS.md")),
            serde_json::json!({"file_path": "/ws/AGENTS.md"})
        );
        assert_eq!(
            tool.load_marker_for("/ws/AGENTS.md").as_deref(),
            Some("Contents of /ws/AGENTS.md")
        );
        // Codex's form: a shell command around the path, quoted as one word.
        tool.path_argument = "command".to_string();
        tool.path_template = Some("cat -- {path}".to_string());
        tool.other_arguments.insert("timeout_ms".to_string(), serde_json::json!(10000));
        assert_eq!(
            serde_json::Value::Object(tool.arguments("/ws/it's/AGENTS.md")),
            serde_json::json!({"command": r"cat -- '/ws/it'\''s/AGENTS.md'", "timeout_ms": 10000})
        );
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

    /// Each refusal of a read injection the proxy could not act on, with the
    /// valid one as the negative control.
    #[test]
    fn validation_refuses_a_read_injection_the_proxy_cannot_act_on() {
        let with = |edit: &dyn Fn(&mut ReadInjection)| {
            let mut injection = claude_read();
            edit(&mut injection);
            let mut spec = spec();
            spec.read_injection = Some(injection);
            spec.validate()
        };
        assert_eq!(with(&|_| {}), Ok(()));
        assert!(with(&|i| i.tool.name = String::new()).is_err());
        assert!(with(&|i| i.tool.path_argument = " ".to_string()).is_err());
        assert!(with(&|i| i.tool.path_template = Some("cat".to_string())).is_err());
        assert!(with(&|i| i.tool.path_template = Some("{path} {path}".to_string())).is_err());
        assert!(with(&|i| i.tool.load_marker = Some("Contents of".to_string())).is_err());
        assert!(
            with(&|i| {
                i.tool.other_arguments.insert("file_path".to_string(), serde_json::json!("x"));
            })
            .is_err()
        );
        assert!(with(&|i| i.values.clear()).is_err());
        assert!(with(&|i| i.values[0].path = PathBuf::from("AGENTS.md")).is_err());
        assert!(with(&|i| i.values[0].key = String::new()).is_err());
        assert!(
            with(&|i| {
                let again = i.values[0].clone();
                i.values.push(again);
            })
            .is_err()
        );
        assert!(
            with(&|i| {
                i.conversation = ConversationRule::Headers {
                    conversation: String::new(),
                    subagent: None,
                }
            })
            .is_err()
        );
        assert!(
            with(&|i| {
                i.conversation = ConversationRule::BodyField {
                    pointer: "session".to_string(),
                }
            })
            .is_err()
        );
    }
}
