// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The compaction capability of each agent, with its provider.
//!
//! [`compaction_capability`] answers, for an agent launched against a given
//! provider: what can **trigger** a compaction, whether the substrate's
//! **instructions** are carried into it, and what **observes** it. A persistent
//! agent that accumulates (the Coordinator, EP12) needs the first two, and is
//! refused at creation on an agent and provider that lack either
//! ([`CompactionCapability::check_accumulating_host`]).
//!
//! The provider matters only for Codex, and it matters a great deal there.
//! Codex reads `compact_prompt` only when it compacts **locally**; with a
//! provider that supports remote compaction it asks the provider to compact,
//! and the provider never sees the instructions. Codex 0.154.0 decides this
//! from the provider alone (`codex-rs/model-provider/src/provider.rs`,
//! `ConfiguredModelProvider::capabilities`): the built-in OpenAI provider and
//! Azure's Responses endpoint compact remotely, every other provider locally.
//! [`CompactionProvider::for_codex_provider`] reproduces that rule, and
//! [`CompactionProvider::for_codex_args`] applies it to the provider Agent
//! Harbor's own Codex launcher selected, read from the command it built.

use serde::{Deserialize, Serialize};

use ah_core::AgentType;

/// The agent versions each row was established against by the
/// `agent_compaction` end-to-end tests (the versions the dev shell pins).
pub const VERIFIED_VERSIONS: &[(&str, &str)] = &[
    ("claude_code", "2.1.272"),
    ("codex", "0.154.0"),
    ("gemini", "0.40.1"),
];

/// The provider a compaction runs against, as far as compaction is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionProvider {
    /// The Anthropic Messages API (Claude Code).
    Anthropic,
    /// The Gemini API (Gemini CLI).
    Gemini,
    /// A Responses provider Codex compacts against **locally**: any provider
    /// other than the built-in OpenAI one and Azure's, including Agent
    /// Harbor's own proxy route when Codex is launched interactively.
    ResponsesLocalCompaction,
    /// A Responses provider Codex asks to compact **remotely**: the built-in
    /// OpenAI provider (whatever its base URL) and Azure's Responses endpoint.
    ResponsesRemoteCompaction,
    /// A provider no surveyed agent compaction path is known for.
    Other,
}

/// The markers Codex 0.154.0 recognises an Azure Responses base URL by
/// (`codex-rs/codex-api/src/provider.rs`, `matches_azure_responses_base_url`).
const AZURE_RESPONSES_MARKERS: [&str; 6] = [
    "openai.azure.",
    "cognitiveservices.azure.",
    "aoai.azure.",
    "azure-api.",
    "azurefd.",
    "windows.net/openai",
];

/// The `name` of Codex's built-in OpenAI provider
/// (`codex-rs/model-provider-info/src/lib.rs`, `OPENAI_PROVIDER_NAME`).
const CODEX_OPENAI_PROVIDER_NAME: &str = "OpenAI";

impl CompactionProvider {
    /// Codex's own rule for a provider, by the provider's `name` (not its
    /// configuration key) and base URL: remote for the built-in OpenAI
    /// provider and for an Azure Responses provider (named `azure`, any case,
    /// or with an Azure base URL), local for every other.
    pub fn for_codex_provider(provider_name: &str, base_url: Option<&str>) -> Self {
        let azure = provider_name.eq_ignore_ascii_case("azure")
            || base_url.is_some_and(|url| {
                let url = url.to_ascii_lowercase();
                AZURE_RESPONSES_MARKERS.iter().any(|marker| url.contains(marker))
            });
        if provider_name == CODEX_OPENAI_PROVIDER_NAME || azure {
            Self::ResponsesRemoteCompaction
        } else {
            Self::ResponsesLocalCompaction
        }
    }

    /// The provider a Codex command line selects, from its `-c` overrides:
    /// the last `model_provider=…` (Codex's default is the built-in `openai`),
    /// that provider's `model_providers.<id>={ name = …, base_url = … }`
    /// definition, and `openai_base_url` for the built-in one.
    ///
    /// This reads the command Agent Harbor's Codex launcher (`crate::codex`)
    /// actually built, because which provider it selects depends on the launch:
    /// pointed at an API server, the interactive TUI runs on a custom
    /// `agent_harbor` provider ([`crate::codex::interactive_custom_api_config_overrides`])
    /// and `codex exec` on the custom HTTP-only `agent_harbor_openai_http`, so
    /// both compact locally; with no API server Codex runs on its built-in
    /// OpenAI provider and compacts remotely. A provider defined only in a
    /// `config.toml` is not visible here and is judged by its configuration
    /// key.
    pub fn for_codex_args<S: AsRef<str>>(args: &[S]) -> Self {
        let overrides: Vec<&str> = args
            .windows(2)
            .filter(|pair| pair[0].as_ref() == "-c")
            .map(|pair| pair[1].as_ref())
            .collect();
        let value_of = |key: &str| {
            overrides.iter().rev().find_map(|item| {
                let (k, v) = item.split_once('=')?;
                (k.trim() == key).then(|| v.trim().to_string())
            })
        };
        let toml_string = |raw: &str| {
            toml::from_str::<toml::Value>(&format!("v = {raw}"))
                .ok()
                .and_then(|doc| doc.get("v").and_then(toml::Value::as_str).map(str::to_string))
        };
        let provider_id = value_of("model_provider")
            .and_then(|raw| toml_string(&raw))
            .unwrap_or_else(|| "openai".to_string());
        if provider_id == "openai" {
            let base_url = value_of("openai_base_url").and_then(|raw| toml_string(&raw));
            return Self::for_codex_provider(CODEX_OPENAI_PROVIDER_NAME, base_url.as_deref());
        }
        let definition = value_of(&format!("model_providers.{provider_id}")).and_then(|raw| {
            toml::from_str::<toml::Value>(&format!("v = {raw}"))
                .ok()
                .and_then(|doc| doc.get("v").cloned())
        });
        let field = |name: &str| {
            definition
                .as_ref()
                .and_then(|table| table.get(name))
                .and_then(toml::Value::as_str)
                .map(str::to_string)
        };
        let name = field("name").unwrap_or_else(|| provider_id.clone());
        Self::for_codex_provider(&name, field("base_url").as_deref())
    }

    /// The stable spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::ResponsesLocalCompaction => "responses_local_compaction",
            Self::ResponsesRemoteCompaction => "responses_remote_compaction",
            Self::Other => "other",
        }
    }
}

/// How the substrate triggers a compaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompactionTriggerMechanism {
    /// A slash command typed into the session's pty
    /// ([`super::trigger::compaction_command`]).
    PtyCommand {
        /// The command.
        command: String,
    },
    /// A request to the agent's app-server.
    AppServerRequest {
        /// The JSON-RPC method.
        method: String,
    },
}

/// Whether, and how, the substrate's instructions reach the compaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstructionCarriage {
    /// Per compaction, appended to the agent's own summarisation prompt.
    PerCall {
        /// Where they go.
        how: String,
    },
    /// Fixed at launch; they **replace** the agent's summarisation prompt, so
    /// they must be a complete prompt, and they apply to every compaction,
    /// manual or automatic.
    AtLaunch {
        /// The setting that carries them.
        setting: String,
    },
    /// Not carried.
    NotCarried {
        /// Why.
        reason: String,
    },
}

/// What reports a compaction to the substrate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompactionObserverMechanism {
    /// Hooks the agent runs at the start and (where it has one) the end.
    Hooks {
        /// The start hook.
        start: String,
        /// The end hook, if the agent has one.
        end: Option<String>,
    },
    /// An app-server thread item spanning the compaction.
    ThreadItem {
        /// The item type.
        item_type: String,
    },
    /// The notice the agent's TUI prints when a compaction completes.
    ScreenNotice,
    /// The LLM API proxy, which sees a remote compaction request.
    ProxyRemoteCompaction,
}

/// The compaction capability of one agent on one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionCapability {
    /// The agent (`AgentType`'s snake-case name).
    pub agent: String,
    /// The provider.
    pub provider: CompactionProvider,
    /// What can trigger a compaction; empty when nothing can.
    pub triggers: Vec<CompactionTriggerMechanism>,
    /// Whether the instructions are carried.
    pub instructions: InstructionCarriage,
    /// What observes a compaction; empty when nothing does.
    pub observers: Vec<CompactionObserverMechanism>,
    /// The agent version the row was established against, when it was.
    pub verified_version: Option<String>,
}

/// One thing an accumulating persistent agent needs and an agent lacks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingCompactionCapability {
    /// Nothing can trigger a compaction.
    Trigger,
    /// The instructions are not carried.
    CarriedInstructions,
}

/// Why an agent and provider cannot host a budgeted accumulating agent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "{agent} on the {provider} provider cannot host an accumulating persistent agent: {}",
    describe_missing(missing, instructions)
)]
pub struct CompactionRefusal {
    /// The agent.
    pub agent: String,
    /// The provider.
    pub provider: &'static str,
    /// What it lacks.
    pub missing: Vec<MissingCompactionCapability>,
    /// The carriage record, so the message can say why instructions are not
    /// carried.
    instructions: InstructionCarriage,
}

fn describe_missing(
    missing: &[MissingCompactionCapability],
    carriage: &InstructionCarriage,
) -> String {
    missing
        .iter()
        .map(|missing| match missing {
            MissingCompactionCapability::Trigger => {
                "the substrate cannot trigger a compaction".to_string()
            }
            MissingCompactionCapability::CarriedInstructions => match carriage {
                InstructionCarriage::NotCarried { reason } => {
                    format!("compaction instructions are not carried ({reason})")
                }
                _ => "compaction instructions are not carried".to_string(),
            },
        })
        .collect::<Vec<_>>()
        .join("; ")
}

impl CompactionCapability {
    /// Whether the substrate can trigger a compaction.
    pub fn can_trigger(&self) -> bool {
        !self.triggers.is_empty()
    }

    /// Whether the instructions reach the compaction.
    pub fn carries_instructions(&self) -> bool {
        !matches!(self.instructions, InstructionCarriage::NotCarried { .. })
    }

    /// Whether the instructions are fixed at launch rather than per call.
    pub fn instructions_at_launch(&self) -> bool {
        matches!(self.instructions, InstructionCarriage::AtLaunch { .. })
    }

    /// Whether the substrate can observe a compaction.
    pub fn can_observe(&self) -> bool {
        !self.observers.is_empty()
    }

    /// The creation-time check for an accumulating persistent agent with a
    /// compaction budget (`specs/Persistent-Agents.md`): the substrate must be
    /// able to both trigger a compaction and carry its instructions. The
    /// refusal names everything that is missing.
    pub fn check_accumulating_host(&self) -> Result<(), CompactionRefusal> {
        let mut missing = Vec::new();
        if !self.can_trigger() {
            missing.push(MissingCompactionCapability::Trigger);
        }
        if !self.carries_instructions() {
            missing.push(MissingCompactionCapability::CarriedInstructions);
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(CompactionRefusal {
                agent: self.agent.clone(),
                provider: self.provider.as_str(),
                missing,
                instructions: self.instructions.clone(),
            })
        }
    }
}

/// `AgentType`'s stable snake-case name (its serde spelling).
pub fn agent_key(agent: &AgentType) -> String {
    match serde_json::to_value(agent) {
        Ok(serde_json::Value::String(name)) => name,
        // `Unknown(name)` serialises as an object; its name is the key.
        _ => match agent {
            AgentType::Unknown(name) => name.clone(),
            other => other.display_name().to_string(),
        },
    }
}

fn verified_version(agent: &str) -> Option<String> {
    VERIFIED_VERSIONS
        .iter()
        .find(|(name, _)| *name == agent)
        .map(|(_, version)| (*version).to_string())
}

fn pty(command: &str) -> CompactionTriggerMechanism {
    CompactionTriggerMechanism::PtyCommand {
        command: command.to_string(),
    }
}

fn hooks(start: &str, end: Option<&str>) -> CompactionObserverMechanism {
    CompactionObserverMechanism::Hooks {
        start: start.to_string(),
        end: end.map(str::to_string),
    }
}

/// The compaction capability of `agent` on `provider`.
///
/// Agents outside the survey report nothing: no trigger, no carried
/// instructions, no observer — they are refused rather than guessed at
/// (`specs/Persistent-Agents.md`: "the verb is not guessable across agents").
pub fn compaction_capability(
    agent: &AgentType,
    provider: CompactionProvider,
) -> CompactionCapability {
    let key = agent_key(agent);
    let (triggers, instructions, observers) = match agent {
        AgentType::ClaudeCode => (
            vec![pty("/compact")],
            InstructionCarriage::PerCall {
                how: "the argument of `/compact`, appended to Claude Code's summarisation \
                      prompt as \"Additional Instructions\""
                    .to_string(),
            },
            vec![hooks("PreCompact", Some("PostCompact"))],
        ),
        AgentType::Codex => {
            let instructions = match provider {
                CompactionProvider::ResponsesRemoteCompaction => InstructionCarriage::NotCarried {
                    reason: "Codex compacts remotely on this provider, and a remote compaction \
                             does not read compact_prompt"
                        .to_string(),
                },
                _ => InstructionCarriage::AtLaunch {
                    setting: "compact_prompt".to_string(),
                },
            };
            let mut observers = vec![
                hooks("PreCompact", Some("PostCompact")),
                CompactionObserverMechanism::ThreadItem {
                    item_type: "contextCompaction".to_string(),
                },
            ];
            if provider == CompactionProvider::ResponsesRemoteCompaction {
                observers.push(CompactionObserverMechanism::ProxyRemoteCompaction);
            }
            (
                vec![
                    pty("/compact"),
                    CompactionTriggerMechanism::AppServerRequest {
                        method: "thread/compact/start".to_string(),
                    },
                ],
                instructions,
                observers,
            )
        }
        AgentType::Gemini => (
            vec![pty("/compress")],
            InstructionCarriage::NotCarried {
                reason: "/compress takes no argument and Gemini CLI has no compaction-prompt \
                         setting"
                    .to_string(),
            },
            vec![
                hooks("PreCompress", None),
                CompactionObserverMechanism::ScreenNotice,
            ],
        ),
        _ => (
            Vec::new(),
            InstructionCarriage::NotCarried {
                reason: "no compaction trigger is known for this agent".to_string(),
            },
            Vec::new(),
        ),
    };
    CompactionCapability {
        verified_version: verified_version(&key),
        agent: key,
        provider,
        triggers,
        instructions,
        observers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn codex_compacts_remotely_only_on_openai_and_azure() {
        use CompactionProvider::*;
        assert_eq!(
            CompactionProvider::for_codex_provider("OpenAI", None),
            ResponsesRemoteCompaction
        );
        assert_eq!(
            CompactionProvider::for_codex_provider("OpenAI", Some("http://127.0.0.1:9/v1")),
            ResponsesRemoteCompaction,
            "moving the built-in provider's base URL keeps it the OpenAI provider"
        );
        assert_eq!(
            CompactionProvider::for_codex_provider("Azure", None),
            ResponsesRemoteCompaction
        );
        assert_eq!(
            CompactionProvider::for_codex_provider(
                "corp",
                Some("https://x.openai.azure.com/openai/v1")
            ),
            ResponsesRemoteCompaction
        );
        assert_eq!(
            CompactionProvider::for_codex_provider("agent_harbor", Some("http://127.0.0.1:9/v1")),
            ResponsesLocalCompaction
        );
        assert_eq!(
            CompactionProvider::for_codex_provider("openai", None),
            ResponsesLocalCompaction,
            "Codex compares the provider's NAME, which is \"OpenAI\" for the built-in one"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_codex_provider_is_read_from_its_overrides() {
        use CompactionProvider::*;
        let interactive: Vec<String> =
            crate::codex::interactive_custom_api_config_overrides("http://h/v1")
                .into_iter()
                .flat_map(|item| ["-c".to_string(), item])
                .collect();
        assert_eq!(
            CompactionProvider::for_codex_args(&interactive),
            ResponsesLocalCompaction
        );
        // `codex exec` moves only `openai_base_url`: still the OpenAI provider.
        assert_eq!(
            CompactionProvider::for_codex_args(&["exec", "-c", "openai_base_url=\"http://h/v1\""]),
            ResponsesRemoteCompaction
        );
        assert_eq!(
            CompactionProvider::for_codex_args::<&str>(&[]),
            ResponsesRemoteCompaction
        );
        // An explicit selection of the built-in provider.
        assert_eq!(
            CompactionProvider::for_codex_args(&["-c", "model_provider=\"openai\""]),
            ResponsesRemoteCompaction
        );
        // A custom provider at an Azure endpoint is remote.
        assert_eq!(
            CompactionProvider::for_codex_args(&[
                "-c",
                "model_providers.corp={ name = \"corp\", base_url = \"https://x.openai.azure.com/openai\" }",
                "-c",
                "model_provider=\"corp\"",
            ]),
            ResponsesRemoteCompaction
        );
        // A provider defined elsewhere is judged by its key.
        assert_eq!(
            CompactionProvider::for_codex_args(&["-c", "model_provider=\"mine\""]),
            ResponsesLocalCompaction
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn refusal_names_what_is_missing() {
        let gemini = compaction_capability(&AgentType::Gemini, CompactionProvider::Gemini);
        let error = gemini.check_accumulating_host().unwrap_err();
        assert_eq!(
            error.missing,
            vec![MissingCompactionCapability::CarriedInstructions]
        );
        let message = error.to_string();
        assert!(
            message.contains("gemini") && message.contains("not carried"),
            "{message}"
        );

        let goose = compaction_capability(&AgentType::Goose, CompactionProvider::Other);
        let error = goose.check_accumulating_host().unwrap_err();
        assert_eq!(
            error.missing,
            vec![
                MissingCompactionCapability::Trigger,
                MissingCompactionCapability::CarriedInstructions
            ]
        );
        assert!(error.to_string().contains("cannot trigger"), "{error}");

        let claude = compaction_capability(&AgentType::ClaudeCode, CompactionProvider::Anthropic);
        claude.check_accumulating_host().unwrap();
        assert_eq!(claude.verified_version.as_deref(), Some("2.1.272"));
    }
}
