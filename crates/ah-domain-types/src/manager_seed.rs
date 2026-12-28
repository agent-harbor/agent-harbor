// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **seed script**: the seeded start of a Manager baseline, as the
//! launcher assembles it and the proxy's feed stage plays it
//! (`specs/Manager-Agent.md` § "The seed script", `FM-AREQ36`).
//!
//! The launcher starts the baseline conversation S with [`SEED_START_PROMPT`]
//! as its first user turn, and S and every fork of it with the Manager's
//! system prompt file (`--append-system-prompt-file`), which is not in the
//! script. The proxy answers S's main-loop requests with the
//! scripted assistant turns ([`SeedScript::steps`]) in order, and the agent
//! executes their tool calls for real. The [`SeedScript::handoff`] turn closes
//! the loop. After it, S is an ordinary baseline that the proxy keeps answering,
//! and the upstream model drives only forks of S: the operator's conversation,
//! and each event's evaluation. [`SeedScript::watches`] are armed in the
//! operator's conversation fork, not in S.
//!
//! The script is pure data: tool-use ids are not in it, and the proxy derives
//! them from position ([`seed_tool_use_id`]), so one script yields the same
//! bytes, and the same cached prefix, in every baseline built from it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The only format version.
pub const SEED_SCRIPT_VERSION: u32 = 1;

/// The largest script, serialized as JSON, a feed spec may carry inline. The
/// spec is one command-line argument in local mode, and Linux caps one at
/// 128 KiB (`MAX_ARG_STRLEN`).
pub const MAX_SEED_SCRIPT_BYTES: usize = 64 * 1024;

/// S's first user turn. Fixed, so it is the same in every baseline.
pub const SEED_START_PROMPT: &str = "Begin the seeded start: load my behaviour files, \
the journal and the workspace index, then hand off.";

/// The environment S and every fork of it run with, so Claude Code leaves the
/// repository's git status (and its built-in commit instructions) out of the
/// prefix: in a git repository it would change with every commit
/// (`specs/Manager-Agent.md` § "The seed script", "Inside a git repository";
/// verified against Claude Code 2.1.322).
pub const SEED_AGENT_ENV: &[(&str, &str)] = &[("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1")];

/// The variables S and its forks always inherit from the launch.
pub const ALWAYS_INHERITED_ENV: &[&str] = &["PATH", "SSH_AUTH_SOCK"];

/// The tool-use id prefix of a scripted call. Distinct from the monitor
/// bootstrap's (`crate::monitor_bootstrap::SYNTHETIC_TOOL_USE_ID_PREFIX`),
/// whose turns are folded out of forwarded requests: seed turns never are.
pub const SEED_TOOL_USE_ID_PREFIX: &str = "toolu_ahseed_";

/// The agent a version-1 script is written for: call names and inputs are
/// this agent's own tool schema.
pub const SEED_AGENT_CLAUDE: &str = "claude";

/// A Manager baseline's seeded start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedScript {
    /// [`SEED_SCRIPT_VERSION`].
    pub version: u32,
    /// Whose tool schema the calls use ([`SEED_AGENT_CLAUDE`]).
    pub agent: String,
    /// The scripted assistant turns, in order.
    pub steps: Vec<SeedStep>,
    /// The final, text-only turn (`end_turn`).
    pub handoff: SeedHandoff,
    /// The Manager's watches, armed in the operator's conversation fork,
    /// never in S. Version 1's proxy refuses a script that lists any: the
    /// launcher keeps this empty and asks the operator's fork to arm them.
    /// An empty `steps` is allowed: the first main-loop turn then gets the
    /// hand-off.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watches: Vec<SeedCall>,
}

/// One scripted assistant turn: optional text, then its calls, which the
/// agent runs in parallel and answers in one user turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedStep {
    /// Text before the calls, when there is any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// At least one call.
    pub calls: Vec<SeedCall>,
}

/// One tool call, in the agent's own schema (Claude Code: `Read {file_path,
/// offset?, limit?}`, `Bash {command, description?, timeout?}`, `Monitor
/// {…}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedCall {
    /// The tool's name, as the agent's request declares it in `tools`.
    pub name: String,
    /// The tool's input, a JSON object.
    pub input: Value,
}

/// The hand-off turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedHandoff {
    /// Its text: says the calls before it were made by Agent Harbor's
    /// launcher on the Manager's behalf.
    pub text: String,
}

/// Why a seed script can't be played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidSeedScript {
    /// `version` is not [`SEED_SCRIPT_VERSION`].
    Version(u32),
    /// `agent` is not one this version supports.
    Agent(String),
    /// The hand-off text is empty.
    EmptyText(&'static str),
    /// Step `step` has no calls.
    EmptyStep { step: usize },
    /// A call (in step `step`, or a watch when `step` is `None`) has an empty
    /// name or an input that is not an object.
    Call { step: Option<usize>, call: usize },
    /// The script is larger than [`MAX_SEED_SCRIPT_BYTES`].
    TooLarge(usize),
}

impl std::fmt::Display for InvalidSeedScript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Version(v) => write!(
                f,
                "seed script version {v} (expected {SEED_SCRIPT_VERSION})"
            ),
            Self::Agent(a) => write!(
                f,
                "seed script agent {a:?} (expected {SEED_AGENT_CLAUDE:?})"
            ),
            Self::EmptyText(what) => write!(f, "seed script {what} is empty"),
            Self::EmptyStep { step } => write!(f, "seed script step {step} has no calls"),
            Self::Call {
                step: Some(step),
                call,
            } => write!(
                f,
                "seed script step {step} call {call} needs a tool name and an object input"
            ),
            Self::Call { step: None, call } => {
                write!(
                    f,
                    "seed script watch {call} needs a tool name and an object input"
                )
            }
            Self::TooLarge(n) => {
                write!(
                    f,
                    "seed script is {n} bytes (at most {MAX_SEED_SCRIPT_BYTES})"
                )
            }
        }
    }
}

impl std::error::Error for InvalidSeedScript {}

impl SeedScript {
    /// The script, checked as the proxy will play it.
    ///
    /// # Errors
    ///
    /// The first rule it breaks ([`InvalidSeedScript`]).
    pub fn validated(self) -> Result<Self, InvalidSeedScript> {
        if self.version != SEED_SCRIPT_VERSION {
            return Err(InvalidSeedScript::Version(self.version));
        }
        if self.agent != SEED_AGENT_CLAUDE {
            return Err(InvalidSeedScript::Agent(self.agent));
        }
        if self.handoff.text.trim().is_empty() {
            return Err(InvalidSeedScript::EmptyText("hand-off text"));
        }
        let call_ok = |call: &SeedCall| !call.name.is_empty() && call.input.is_object();
        for (step, turn) in self.steps.iter().enumerate() {
            if turn.calls.is_empty() {
                return Err(InvalidSeedScript::EmptyStep { step });
            }
            if let Some(call) = turn.calls.iter().position(|c| !call_ok(c)) {
                return Err(InvalidSeedScript::Call {
                    step: Some(step),
                    call,
                });
            }
        }
        if let Some(call) = self.watches.iter().position(|c| !call_ok(c)) {
            return Err(InvalidSeedScript::Call { step: None, call });
        }
        let size = serde_json::to_vec(&self).map(|bytes| bytes.len()).unwrap_or(usize::MAX);
        if size > MAX_SEED_SCRIPT_BYTES {
            return Err(InvalidSeedScript::TooLarge(size));
        }
        Ok(self)
    }
}

/// The tool-use id of call `call` of step `step` (both from 0).
pub fn seed_tool_use_id(step: usize, call: usize) -> String {
    format!("{SEED_TOOL_USE_ID_PREFIX}{step}_{call}")
}

/// Whether a baseline's seed was handed off or failed, as the proxy keeps it
/// in the baseline's feed-stage state directory ([`state_path`]). The proxy
/// writes it; the proxy (for the baseline's and its forks' turns) and the
/// server (adopting a baseline) read it with [`read_state`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedState {
    /// The hand-off turn was answered.
    pub handed_off: bool,
    /// The seed failed.
    pub failed: bool,
}

/// The file that keeps the baseline `conversation`'s [`SeedState`] in its
/// feed-stage state directory: `<sha256 of the conversation>.seed.json`.
pub fn state_path(state_dir: &std::path::Path, conversation: &str) -> std::path::PathBuf {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let digest = sha2::Sha256::digest(conversation.as_bytes());
    let mut name = String::with_capacity(digest.len() * 2 + ".seed.json".len());
    for byte in digest {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".seed.json");
    state_dir.join(name)
}

/// The baseline's kept [`SeedState`]. A missing file is a seed not yet
/// handed off; one that cannot be read or parsed is taken as failed, since
/// whether the seed completed is then unknown and a turn must not reach the
/// model, nor a fork be made, on a guess.
pub fn read_state(state_dir: &std::path::Path, conversation: &str) -> SeedState {
    const UNKNOWN: SeedState = SeedState {
        handed_off: false,
        failed: true,
    };
    match std::fs::read(state_path(state_dir, conversation)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(UNKNOWN),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => SeedState::default(),
        Err(_) => UNKNOWN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn script() -> SeedScript {
        SeedScript {
            version: 1,
            agent: "claude".into(),
            steps: vec![SeedStep {
                text: Some("Reading my behaviour files.".into()),
                calls: vec![SeedCall {
                    name: "Read".into(),
                    input: json!({"file_path": "/w/AGENTS.md"}),
                }],
            }],
            handoff: SeedHandoff {
                text: "Seeded.".into(),
            },
            watches: vec![],
        }
    }

    #[test]
    fn a_script_round_trips_through_its_json_form() {
        let s = script().validated().unwrap();
        let text = serde_json::to_string(&s).unwrap();
        assert!(!text.contains("watches"), "no watches, no key: {text}");
        assert_eq!(serde_json::from_str::<SeedScript>(&text).unwrap(), s);
    }

    #[test]
    fn ids_are_positional_and_never_the_bootstraps() {
        assert_eq!(seed_tool_use_id(2, 0), "toolu_ahseed_2_0");
        assert!(
            !SEED_TOOL_USE_ID_PREFIX
                .starts_with(crate::monitor_bootstrap::SYNTHETIC_TOOL_USE_ID_PREFIX)
        );
    }

    #[test]
    fn an_unplayable_script_is_refused() {
        let mut s = script();
        s.version = 2;
        assert_eq!(s.validated(), Err(InvalidSeedScript::Version(2)));
        let mut s = script();
        s.agent = "codex".into();
        assert!(matches!(s.validated(), Err(InvalidSeedScript::Agent(_))));
        let mut s = script();
        s.handoff.text = " ".into();
        assert!(matches!(
            s.validated(),
            Err(InvalidSeedScript::EmptyText(_))
        ));
        let mut s = script();
        s.steps[0].calls.clear();
        assert_eq!(s.validated(), Err(InvalidSeedScript::EmptyStep { step: 0 }));
        let mut s = script();
        s.steps[0].calls[0].input = json!("not an object");
        assert_eq!(
            s.validated(),
            Err(InvalidSeedScript::Call {
                step: Some(0),
                call: 0
            })
        );
        let mut s = script();
        s.handoff.text = "x".repeat(MAX_SEED_SCRIPT_BYTES);
        assert!(matches!(s.validated(), Err(InvalidSeedScript::TooLarge(_))));
    }

    #[test]
    fn unknown_fields_are_refused() {
        let mut v = serde_json::to_value(script()).unwrap();
        v["extra"] = json!(1);
        assert!(serde_json::from_value::<SeedScript>(v).is_err());
    }
}
