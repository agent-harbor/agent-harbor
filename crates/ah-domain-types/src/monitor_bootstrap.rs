// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The contract between the session launcher and the LLM API proxy for the
//! **first-response `ah agent notifications` bootstrap**
//! (`specs/Agent-Notification-Channel.md` § "Proxy first-response monitor
//! bootstrap").
//!
//! `ah agent notifications` must run *inside* the coding agent's own
//! background stream-watching tool for its output to reach the model, so
//! nothing outside the agent can start it. The proxy can: on the session's
//! first main-loop request it answers, in the provider's wire format, with an
//! assistant turn that calls that tool on `ah agent notifications`, and the agent
//! harness runs it.
//!
//! Which tool, with which input, for which agent versions, is a
//! version-pinned claim about a third-party agent. It is recorded once, in
//! the agent capability record (`ah_agents::notification_capability`), and
//! the launcher — which knows the agent and probes its version — resolves it
//! into one [`MonitorBootstrapSpec`] per session and hands it to the proxy.
//! The proxy therefore never needs its own copy of the record; it re-checks
//! only what can change per request (the requesting agent's `User-Agent`
//! version, whether the request comes from the session's own top-level
//! conversation, and whether the harness actually offers the tool — declared
//! in the request's `tools`, or announced as deferred behind tool search).
//!
//! The spec also carries the session's **organization**. A session id means
//! something only inside its organization (the M1/M2 tenancy rule), and the
//! managed proxy serves sessions of every organization from one process, so
//! the organization travels per session from the launcher — which
//! authenticated it — rather than being read from the proxy's own environment.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::agent_version::{check_version_in_range, user_agent_product_version};

/// The assistant text of the synthesized turn, verbatim from the spec
/// (`specs/Agent-Notification-Channel.md` ANC-AREQ6).
pub const BOOTSTRAP_ASSISTANT_TEXT: &str = "I'll enable all agent-harbor notifications.";

/// The assistant texts earlier releases gave the synthesized turn. A
/// conversation recorded by one of them and resumed under this release
/// replays its turn with that text, and the fold removes it just as it
/// removes [`BOOTSTRAP_ASSISTANT_TEXT`], so the provider is sent the same
/// request either way (`specs/Agent-Notification-Channel.md` § "What the
/// provider is sent: the fold"). Append to it whenever the text changes;
/// never remove an entry, since old transcripts never go away.
pub const EARLIER_BOOTSTRAP_ASSISTANT_TEXTS: &[&str] =
    &["I'm working in Agent Harbor, so I must launch the event notification monitor."];

/// Whether `text` is the synthesized turn's assistant text, current or from an
/// earlier release.
#[must_use]
pub fn is_bootstrap_assistant_text(text: &str) -> bool {
    text == BOOTSTRAP_ASSISTANT_TEXT || EARLIER_BOOTSTRAP_ASSISTANT_TEXTS.contains(&text)
}

/// The `description` the synthesized tool call gives the monitor; Claude Code
/// shows it in every notification the monitor raises.
pub const MONITOR_DESCRIPTION: &str = "Agent Harbor event notifications";

/// Every tool-use id the proxy synthesizes starts with this. It marks the
/// call as Agent Harbor's in the agent's own transcript, and it is how the
/// proxy recognises the synthesized turn when the agent replays it in later
/// requests — including after a proxy restart or a resumed conversation,
/// where no in-memory record of the id survives. The characters stay inside
/// `[A-Za-z0-9_-]`, the set the Anthropic Messages API accepts for tool-use
/// ids.
pub const SYNTHETIC_TOOL_USE_ID_PREFIX: &str = "toolu_agentharbor_monitor_";

/// Every message id the proxy synthesizes starts with this, so the turn is
/// never indistinguishable from provider output (`specs/Active-Proxy.md`
/// § "Audit and observability").
pub const SYNTHETIC_MESSAGE_ID_PREFIX: &str = "msg_agentharbor_";

/// The response header the proxy sets on a synthesized response; its value
/// names what was synthesized ([`SYNTHESIZED_MONITOR_BOOTSTRAP`]).
pub const SYNTHESIZED_RESPONSE_HEADER: &str = "x-agent-harbor-synthesized";

/// [`SYNTHESIZED_RESPONSE_HEADER`]'s value for the monitor bootstrap.
pub const SYNTHESIZED_MONITOR_BOOTSTRAP: &str = "monitor-bootstrap";

/// [`SYNTHESIZED_RESPONSE_HEADER`]'s value for a re-arm of an ended monitor
/// watch (`specs/Agent-Notification-Channel.md` § "Keeping the monitor armed:
/// proxy re-arm after expiry").
pub const SYNTHESIZED_MONITOR_REARM: &str = "monitor-rearm";

/// Every tool-use id of a synthesized re-arm starts with this, followed by
/// the re-arm's ordinal in the session (`toolu_agentharbor_monitor_rearm_<n>`).
/// It carries [`SYNTHETIC_TOOL_USE_ID_PREFIX`], so the fold and every reader
/// keyed on that prefix treat a re-arm exactly as the bootstrap's turn.
pub const SYNTHETIC_REARM_TOOL_USE_ID_PREFIX: &str = "toolu_agentharbor_monitor_rearm_";

/// The default of `[notifications] monitor-rearm-min-interval`: the proxy
/// never re-arms a session's monitor twice within this interval.
pub const DEFAULT_MONITOR_REARM_MIN_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The default of `[notifications] monitor-rearm-max`: the most re-arms one
/// session gets — enough for four days of 30-minute watches.
pub const DEFAULT_MONITOR_REARM_MAX: u32 = 200;

/// The bounds on the proxy's re-arms of one session's monitor
/// (`specs/Agent-Notification-Channel.md` § "Keeping the monitor armed",
/// step 4), resolved by the launcher from the two `[notifications]` keys.
/// A spec written before re-arm existed carries none and gets the defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorRearmBounds {
    /// `monitor-rearm-min-interval`, in whole seconds.
    pub min_interval_secs: u64,
    /// `monitor-rearm-max`.
    pub max: u32,
}

impl Default for MonitorRearmBounds {
    fn default() -> Self {
        Self {
            min_interval_secs: DEFAULT_MONITOR_REARM_MIN_INTERVAL.as_secs(),
            max: DEFAULT_MONITOR_REARM_MAX,
        }
    }
}

impl MonitorRearmBounds {
    /// `monitor-rearm-min-interval` as a duration.
    pub fn min_interval(&self) -> Duration {
        Duration::from_secs(self.min_interval_secs)
    }
}

/// The file name the proxy's synthesized-turn audit ledger takes inside a
/// request-capture directory when the spec names no ledger of its own.
pub const SYNTHESIZED_TURN_LEDGER_FILE: &str = "synthesized-turns.jsonl";

/// Every request header a capability record row names as a harness
/// conversation-identity header ([`HarnessConversation`]), lower case.
///
/// The managed proxy reduces a request's headers to the few it acts on before
/// routing it; it keeps these so the bootstrap can tell the session's own
/// conversation from a sub-agent's or another process's. The capability record
/// (`ah_agents::notification_capability`) asserts that every header its rows
/// name is listed here, so the two cannot drift apart.
pub const CONVERSATION_IDENTITY_HEADERS: &[&str] =
    &["x-claude-code-session-id", "x-claude-code-agent-id"];

/// A background stream-watching tool, as the agent declares it in the
/// request's `tools`: the tool the synthesized call invokes and the input
/// fields it fills.
///
/// Claude Code's `Monitor` is the one verified contract: `command` runs the
/// script, every stdout line becomes a notification in the conversation,
/// `description` labels those notifications, and the watch ends when the
/// script exits — or, unless `persistent` is declared and set, at the
/// `timeout_ms` deadline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamWatchToolContract {
    /// The tool's name in the request's `tools`.
    pub name: String,
    /// The string field carrying the shell command.
    pub command_field: String,
    /// The string field carrying the human-readable description.
    pub description_field: String,
    /// The boolean field that keeps the watch alive for the whole session,
    /// when the agent version declares one. Set to `true` whenever the
    /// request's schema declares it.
    pub persistent_field: Option<String>,
    /// The numeric field carrying the watch's deadline in milliseconds, when
    /// the agent declares one. Filled with the schema's own `maximum` (else
    /// [`Self::deadline_max_ms`]) so a bounded watch lives as long as the
    /// harness allows.
    pub deadline_field: Option<String>,
    /// The longest deadline the contract was verified to accept.
    pub deadline_max_ms: u64,
}

/// How the agent harness advertises a tool it **defers behind tool search**,
/// whose schema the request then does not carry.
///
/// Claude Code defers `Monitor` (`shouldDefer`) whenever its tool search is
/// on: the tool is left out of the request's `tools` until the model loads it
/// with the search tool, and its name is listed under [`Self::heading`] in a
/// text block of the conversation. The harness still runs a call of the tool by
/// name, validating the input against the tool's own schema — deferral only
/// adds a hint when that validation fails — and the synthesized call never
/// reaches the provider (it is folded out). So the proxy may synthesize the
/// call for an announced deferred tool, filling the input from the
/// version-pinned contract, which the capability record states validates
/// against every schema variant of its verified range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredToolAnnouncement {
    /// The harness's tool-search tool, which a request declares in `tools`
    /// whenever deferral is on (`ToolSearch`).
    pub search_tool: String,
    /// The text that opens the list of deferred tool names, one name per
    /// following line, up to the first blank line.
    pub heading: String,
}

/// How a request names the **harness conversation** it belongs to, so the
/// proxy bootstraps only the session's own top-level conversation — never a
/// sub-agent's request, nor a request from another agent process that shares
/// the proxy's environment.
///
/// For Claude Code: every request carries `X-Claude-Code-Session-Id`, the
/// process's session id (which `--session-id` pins at launch); a request a
/// sub-agent (the `Agent`/`Task` tool) makes also carries
/// `x-claude-code-agent-id`; a nested `claude` process has its own session id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessConversation {
    /// The request header carrying the harness's conversation id, lower case.
    pub session_header: String,
    /// The request header a harness sets only on its sub-agents' requests,
    /// lower case.
    pub subagent_header: String,
    /// The conversation id the launcher started the agent under. `None` when
    /// it pinned none: the session's first main-loop request is then taken as
    /// its own.
    pub pinned_id: Option<String>,
}

/// One session's monitor bootstrap, resolved by the launcher from the agent's
/// capability record and handed to the proxy (`raw-tls-mitm-launch
/// --monitor-bootstrap`, or the `monitor_bootstrap` field of a proxy
/// session).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorBootstrapSpec {
    /// The agent's capability-record key (`claude_code`).
    pub agent: String,
    /// The version the launcher probed, which the record verified.
    pub agent_version: String,
    /// The record's verified range, inclusive. The proxy re-checks every
    /// request's `User-Agent` version against it.
    pub verified_first: String,
    /// See [`Self::verified_first`].
    pub verified_last: String,
    /// The `User-Agent` product token that names the requesting agent and its
    /// version (`claude-cli` for Claude Code).
    pub user_agent_product: String,
    /// The tool the synthesized call invokes.
    pub tool: StreamWatchToolContract,
    /// How the harness announces the tool when it defers it behind tool
    /// search; `None` when it never does, and an undeclared tool is then not
    /// offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_deferral: Option<DeferredToolAnnouncement>,
    /// How a request names its harness conversation; `None` when the agent's
    /// requests carry no such identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<HarnessConversation>,
    /// The Agent Harbor session the monitor streams.
    pub session_id: String,
    /// The organization the session belongs to, which the session id is
    /// interpreted in: the presence check reads `(org_id, session_id)`. Named
    /// by the launcher from the organization it authenticated, never derived
    /// from a proxy's own environment.
    pub org_id: String,
    /// The daemon database holding the session's queue, consulted for a
    /// monitor that is already attached. `None` skips that check.
    pub database: Option<PathBuf>,
    /// The exact shell command the synthesized call runs: `ah agent notifications`
    /// bound to the session and its database.
    pub command: String,
    /// Where the proxy records the synthesized turn (`specs/Active-Proxy.md`
    /// § "Audit and observability"). The transparent-capture proxy defaults
    /// it to [`SYNTHESIZED_TURN_LEDGER_FILE`] in its capture directory; a
    /// proxy with no ledger does not synthesize.
    pub ledger: Option<PathBuf>,
    /// The bounds on re-arming the monitor after its watch ends
    /// ([`MonitorRearmBounds`]); the defaults when the spec names none.
    #[serde(default)]
    pub rearm: MonitorRearmBounds,
}

/// Why a [`MonitorBootstrapSpec`] cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidMonitorBootstrapSpec {
    /// A field that must carry text is empty or padded.
    BlankField(&'static str),
    /// The verified range does not parse or is reversed.
    Range(String),
    /// A conversation-identity header name is not a lower-case HTTP token.
    HeaderName(String),
}

impl std::fmt::Display for InvalidMonitorBootstrapSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BlankField(field) => write!(
                f,
                "monitor bootstrap spec field `{field}` is empty or padded with whitespace"
            ),
            Self::Range(range) => {
                write!(
                    f,
                    "monitor bootstrap spec has an unusable verified range: {range}"
                )
            }
            Self::HeaderName(name) => write!(
                f,
                "monitor bootstrap spec names {name:?} as a request header, which is not a \
                 lower-case HTTP header name"
            ),
        }
    }
}

impl std::error::Error for InvalidMonitorBootstrapSpec {}

impl MonitorBootstrapSpec {
    /// Check the fields a proxy relies on, once, when it receives the spec.
    pub fn validate(&self) -> Result<(), InvalidMonitorBootstrapSpec> {
        for (field, value) in [
            ("agent", &self.agent),
            ("agent_version", &self.agent_version),
            ("user_agent_product", &self.user_agent_product),
            ("tool.name", &self.tool.name),
            ("tool.command_field", &self.tool.command_field),
            ("tool.description_field", &self.tool.description_field),
            ("session_id", &self.session_id),
            ("org_id", &self.org_id),
            ("command", &self.command),
        ] {
            if is_blank_or_padded(value) {
                return Err(InvalidMonitorBootstrapSpec::BlankField(field));
            }
        }
        if let Some(deferral) = &self.tool_deferral {
            for (field, value) in [
                ("tool_deferral.search_tool", &deferral.search_tool),
                ("tool_deferral.heading", &deferral.heading),
            ] {
                if is_blank_or_padded(value) {
                    return Err(InvalidMonitorBootstrapSpec::BlankField(field));
                }
            }
        }
        if let Some(conversation) = &self.conversation {
            for name in [&conversation.session_header, &conversation.subagent_header] {
                if !is_lower_case_header_name(name) {
                    return Err(InvalidMonitorBootstrapSpec::HeaderName(name.clone()));
                }
            }
            if conversation.pinned_id.as_deref().is_some_and(is_blank_or_padded) {
                return Err(InvalidMonitorBootstrapSpec::BlankField(
                    "conversation.pinned_id",
                ));
            }
        }
        let first = crate::agent_version::parse_agent_version(&self.verified_first);
        let last = crate::agent_version::parse_agent_version(&self.verified_last);
        match (first, last) {
            (Some(first), Some(last)) if first <= last => Ok(()),
            _ => Err(InvalidMonitorBootstrapSpec::Range(format!(
                "{}..={}",
                self.verified_first, self.verified_last
            ))),
        }
    }

    /// Whether the request's `User-Agent` names this spec's agent at all (with
    /// a version, in range or not). A request that does not is another
    /// program's, sharing the proxy's environment, and is never the session's
    /// first main-loop request.
    pub fn user_agent_names_agent(&self, user_agent: Option<&str>) -> bool {
        user_agent
            .and_then(|value| user_agent_product_version(value, &self.user_agent_product))
            .is_some()
    }

    /// Whether the request's `User-Agent` names this spec's agent at a version
    /// inside the verified range. A missing header, a header that does not
    /// name the agent, or a version outside the range does not qualify: the
    /// request may come from another program sharing the proxy, or from an
    /// agent build the contract was never checked against, and failing
    /// closed costs one missed bootstrap where failing open would put a tool
    /// call into a client that may not have the tool.
    pub fn requesting_agent_qualifies(&self, user_agent: Option<&str>) -> Result<(), String> {
        let Some(user_agent) = user_agent.filter(|value| !value.trim().is_empty()) else {
            return Err(format!(
                "the request carries no User-Agent naming {}",
                self.user_agent_product
            ));
        };
        let Some(version) = user_agent_product_version(user_agent, &self.user_agent_product) else {
            return Err(format!(
                "the request's User-Agent {user_agent:?} does not name {} with a version",
                self.user_agent_product
            ));
        };
        check_version_in_range(&version, &self.verified_first, &self.verified_last)
            .map_err(|reason| format!("{} {reason}", self.user_agent_product))
    }
}

/// Whether a text field is empty or carries surrounding whitespace.
fn is_blank_or_padded(value: &str) -> bool {
    value.is_empty() || value.trim() != value
}

/// Whether `name` is a lower-case HTTP header name: a non-empty RFC 9110
/// token restricted to lower-case letters, digits and `-`, the spelling the
/// proxies look headers up by.
///
/// <https://www.rfc-editor.org/rfc/rfc9110#section-5.1>
fn is_lower_case_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> MonitorBootstrapSpec {
        MonitorBootstrapSpec {
            agent: "claude_code".into(),
            agent_version: "2.1.272".into(),
            verified_first: "2.1.140".into(),
            verified_last: "2.1.300".into(),
            user_agent_product: "claude-cli".into(),
            tool: StreamWatchToolContract {
                name: "Monitor".into(),
                command_field: "command".into(),
                description_field: "description".into(),
                persistent_field: Some("persistent".into()),
                deadline_field: Some("timeout_ms".into()),
                deadline_max_ms: 3_600_000,
            },
            tool_deferral: Some(DeferredToolAnnouncement {
                search_tool: "ToolSearch".into(),
                heading: "The following deferred tools are now available via ToolSearch.".into(),
            }),
            conversation: Some(HarnessConversation {
                session_header: "x-claude-code-session-id".into(),
                subagent_header: "x-claude-code-agent-id".into(),
                pinned_id: Some("6f1c1d1e-0000-4000-8000-000000000001".into()),
            }),
            session_id: "ses-1".into(),
            org_id: "00000000-0000-0000-0000-000000000000".into(),
            database: None,
            command: "ah agent notifications".into(),
            ledger: None,
            rearm: MonitorRearmBounds::default(),
        }
    }

    #[test]
    fn a_complete_spec_validates_and_a_blank_or_reversed_one_does_not() {
        assert_eq!(spec().validate(), Ok(()));
        let mut blank = spec();
        blank.command = " ".into();
        assert_eq!(
            blank.validate(),
            Err(InvalidMonitorBootstrapSpec::BlankField("command"))
        );
        let mut reversed = spec();
        reversed.verified_first = "2.1.301".into();
        assert!(matches!(
            reversed.validate(),
            Err(InvalidMonitorBootstrapSpec::Range(_))
        ));
        let mut no_org = spec();
        no_org.org_id = String::new();
        assert_eq!(
            no_org.validate(),
            Err(InvalidMonitorBootstrapSpec::BlankField("org_id")),
            "a session id means nothing outside its organization"
        );
        let mut bad_header = spec();
        bad_header.conversation.as_mut().expect("conversation").session_header =
            "X-Claude-Code-Session-Id".into();
        assert!(matches!(
            bad_header.validate(),
            Err(InvalidMonitorBootstrapSpec::HeaderName(_))
        ));
        let mut blank_pin = spec();
        blank_pin.conversation.as_mut().expect("conversation").pinned_id = Some(" ".into());
        assert_eq!(
            blank_pin.validate(),
            Err(InvalidMonitorBootstrapSpec::BlankField(
                "conversation.pinned_id"
            ))
        );
    }

    #[test]
    fn the_spec_round_trips_and_older_specs_without_the_optional_contracts_parse() {
        let spec = spec();
        let json = serde_json::to_value(&spec).expect("encode");
        assert_eq!(
            serde_json::from_value::<MonitorBootstrapSpec>(json.clone()).expect("decode"),
            spec
        );
        let mut bare = json;
        let object = bare.as_object_mut().expect("object");
        object.remove("tool_deferral");
        object.remove("conversation");
        object.remove("rearm");
        let parsed: MonitorBootstrapSpec = serde_json::from_value(bare.clone()).expect("decode");
        assert_eq!(parsed.tool_deferral, None);
        assert_eq!(parsed.conversation, None);
        assert_eq!(
            parsed.rearm,
            MonitorRearmBounds {
                min_interval_secs: 300,
                max: 200
            },
            "a spec written before re-arm existed gets the [notifications] defaults"
        );
        object_without(&mut bare, "org_id");
        assert!(
            serde_json::from_value::<MonitorBootstrapSpec>(bare).is_err(),
            "a spec that names no organization does not parse"
        );
    }

    fn object_without(value: &mut serde_json::Value, key: &str) {
        value.as_object_mut().expect("object").remove(key);
    }

    #[test]
    fn only_a_user_agent_naming_the_agent_inside_the_range_qualifies() {
        let spec = spec();
        assert_eq!(
            spec.requesting_agent_qualifies(Some("claude-cli/2.1.272 (external, cli)")),
            Ok(())
        );
        for user_agent in [
            None,
            Some(""),
            Some("node-fetch/1.0"),
            Some("claude-cli/2.1.139 (external, cli)"),
            Some("claude-cli/2.1.301 (external, cli)"),
        ] {
            assert!(
                spec.requesting_agent_qualifies(user_agent).is_err(),
                "{user_agent:?} must not qualify"
            );
        }
        assert!(spec.user_agent_names_agent(Some("claude-cli/2.1.301 (external, cli)")));
        assert!(!spec.user_agent_names_agent(Some("node-fetch/1.0")));
        assert!(!spec.user_agent_names_agent(None));
    }
}
