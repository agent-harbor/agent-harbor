// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extension manifest pieces Shared Agent Configuration adds:
//! `[[commands]]`, `[[instructions]]`, `[[subagents]]` and `[[hooks]]`
//! (`specs/Shared-Agent-Configuration/README.md` § "One translator:
//! configuration becomes an implicit Extension").
//!
//! At launch the resolved `[agent-config]` section becomes one **implicit
//! Extension** named [`IMPLICIT_EXTENSION_NAME`], handed to the translator
//! together with the task's enabled Extensions. These tables let an ordinary
//! Extension ship the same items, so one translator (`ah_agents::agent_config`)
//! delivers both. Each piece carries the fields of the configuration key it
//! mirrors (`agent-config.commands.<name>` and so on), plus the item's `name`
//! (a hook's `id`), because a manifest table is an array rather than a map.
//!
//! Field spellings are `snake_case`, as every other manifest table is; the
//! enumerated values (a rule's `apply`, a hook's `event`, an effort level) are
//! the configuration's own enums, so one spelling (`pre-tool-use`,
//! `model-decision`) is valid in both places.
//!
//! The checks the configuration loader runs on `[agent-config]` (name syntax,
//! the template grammar, neutral tool names, hook matchers, agent names) are
//! run here too, with the same functions
//! (`ah_config_types::agent_config::validate`), so an Extension cannot carry a
//! command the configuration would refuse.

use std::collections::HashSet;

use ah_config_types::agent_config::validate::{
    analyse_template, parse_neutral_tool, validate_agent_name, validate_argument_name,
    validate_command_name, validate_hook_id, validate_hook_matcher, validate_item_name,
};
use ah_config_types::agent_config::{
    Effort, HookCommand, HookEvent, HookOnFailure, RuleApply, hook_command_is_empty,
};
use serde::{Deserialize, Serialize};

use crate::ExtensionError;

pub use ah_config_types::agent_config::IMPLICIT_EXTENSION_NAME;

/// A `[[commands]]` entry: a user-defined slash command
/// (`specs/Shared-Agent-Configuration/Commands.md`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandPiece {
    /// The command name: lowercase letters, digits and `-`, optionally
    /// namespaced with `:` (`git:summary`).
    pub name: String,
    /// One line shown in the agent's command list.
    pub description: String,
    /// The template, inline. Exactly one of `prompt` and `prompt_file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The template, from a file relative to the Extension root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_file: Option<String>,
    /// Shown while typing, e.g. `<file> [focus]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    /// Names for the positional arguments, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<String>,
    /// Run the command on this model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Run the command in this subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    /// Deliver only to these agents (`--agent` spellings). Empty: every agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Fail the launch when the command cannot be delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

/// An `[[instructions]]` entry: a scoped instruction rule
/// (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md`). The
/// manifest's `[[rules]]` table belongs to Active Proxy packages, hence the
/// name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstructionPiece {
    /// The rule's name.
    pub name: String,
    /// The rule's text, inline. Exactly one of `text` and `file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The rule, from a file relative to the Extension root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// When the rule is in context. Default `always`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply: Option<RuleApply>,
    /// Workspace-relative globs; required with `apply = "paths"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// What the model or the user selects the rule by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Deliver only to these agents. Empty: every agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Fail the launch when the rule cannot be delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

/// A `[[subagents]]` entry: a custom subagent
/// (`specs/Shared-Agent-Configuration/Subagents.md`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentPiece {
    /// The subagent's name.
    pub name: String,
    /// When the main agent should delegate to it.
    pub description: String,
    /// The system prompt, inline. Exactly one of `prompt` and `prompt_file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The system prompt, from a file relative to the Extension root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_file: Option<String>,
    /// Neutral tool names it may use. Empty: the main agent's tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Neutral tool names removed from `tools`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disallowed_tools: Vec<String>,
    /// Shorthand for `disallowed_tools = ["edit", "write", "shell"]`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// `inherit`, a tier or an exact model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// A turn limit, where the agent has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Deliver only to these agents. Empty: every agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Fail the launch when the subagent cannot be delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

/// A `[[hooks]]` entry: a lifecycle hook
/// (`specs/Shared-Agent-Configuration/Hooks.md`). Code-bearing, so an
/// Extension carrying one is privileged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookPiece {
    /// The hook's identifier, unique within the Extension.
    pub id: String,
    /// The neutral event.
    pub event: HookEvent,
    /// For tool events: a neutral tool name or a glob over them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    /// The command: a shell string or an argv array.
    pub command: HookCommand,
    /// Seconds before the command is stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
    /// What a crash or timeout means on a blocking event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_failure: Option<HookOnFailure>,
    /// Register only in these agents. Empty: every agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
}

/// The four piece lists of one manifest, borrowed.
pub struct AgentConfigPieces<'a> {
    /// `[[commands]]`.
    pub commands: &'a [CommandPiece],
    /// `[[instructions]]`.
    pub instructions: &'a [InstructionPiece],
    /// `[[subagents]]`.
    pub subagents: &'a [SubagentPiece],
    /// `[[hooks]]`.
    pub hooks: &'a [HookPiece],
}

impl AgentConfigPieces<'_> {
    /// Whether the manifest carries any of the four pieces.
    pub fn any(&self) -> bool {
        !self.commands.is_empty()
            || !self.instructions.is_empty()
            || !self.subagents.is_empty()
            || !self.hooks.is_empty()
    }

    /// Whether a piece runs code: a hook, or a command whose template may run a
    /// shell command (`!{…}` inline, or a template read from a file, whose
    /// text the manifest check cannot see).
    pub fn bear_code(&self) -> bool {
        !self.hooks.is_empty()
            || self.commands.iter().any(|command| {
                command.prompt_file.is_some()
                    || command.prompt.as_deref().is_some_and(|prompt| {
                        analyse_template(prompt, &command.arguments)
                            .is_ok_and(|analysis| analysis.features.shell)
                    })
            })
    }

    /// Check every piece; the first problem is the error, naming the
    /// Extension, the table and the item.
    pub fn validate(&self, extension: &str) -> Result<(), ExtensionError> {
        let fault = |table: &str, item: &str, problem: String| {
            ExtensionError::Validation(format!(
                "extra '{extension}': [[{table}]] '{item}': {problem}"
            ))
        };
        let check_agents = |table: &str, item: &str, agents: &[String]| {
            agents.iter().try_for_each(|agent| {
                validate_agent_name(agent).map_err(|problem| fault(table, item, problem))
            })
        };
        let unique = |table: &str, names: Vec<&str>| {
            let mut seen = HashSet::new();
            for name in names {
                if !seen.insert(name) {
                    return Err(fault(
                        table,
                        name,
                        "the name appears twice in the manifest".to_string(),
                    ));
                }
            }
            Ok(())
        };

        for command in self.commands {
            let name = command.name.as_str();
            validate_command_name(name).map_err(|problem| fault("commands", name, problem))?;
            if command.description.trim().is_empty() {
                return Err(fault(
                    "commands",
                    name,
                    "description must not be empty".into(),
                ));
            }
            for argument in &command.arguments {
                validate_argument_name(argument)
                    .map_err(|problem| fault("commands", name, problem))?;
            }
            match (&command.prompt, &command.prompt_file) {
                (Some(prompt), None) => {
                    analyse_template(prompt, &command.arguments)
                        .map_err(|problem| fault("commands", name, format!("prompt: {problem}")))?;
                }
                (None, Some(path)) => {
                    crate::payload::validate_path(path).map_err(|error| {
                        fault("commands", name, format!("prompt_file = '{path}': {error}"))
                    })?;
                }
                _ => {
                    return Err(fault(
                        "commands",
                        name,
                        "exactly one of `prompt` and `prompt_file` is required".into(),
                    ));
                }
            }
            check_agents("commands", name, &command.agents)?;
        }
        unique(
            "commands",
            self.commands.iter().map(|c| c.name.as_str()).collect(),
        )?;

        for rule in self.instructions {
            let name = rule.name.as_str();
            validate_item_name(name).map_err(|problem| fault("instructions", name, problem))?;
            match (&rule.text, &rule.file) {
                (Some(_), None) => {}
                (None, Some(path)) => {
                    crate::payload::validate_path(path).map_err(|error| {
                        fault("instructions", name, format!("file = '{path}': {error}"))
                    })?;
                }
                _ => {
                    return Err(fault(
                        "instructions",
                        name,
                        "exactly one of `text` and `file` is required".into(),
                    ));
                }
            }
            let apply = rule.apply.unwrap_or(RuleApply::Always);
            if apply == RuleApply::Paths && rule.paths.is_empty() {
                return Err(fault(
                    "instructions",
                    name,
                    "`paths` is required with apply = \"paths\"".into(),
                ));
            }
            if apply != RuleApply::Paths && !rule.paths.is_empty() {
                return Err(fault(
                    "instructions",
                    name,
                    "`paths` is allowed only with apply = \"paths\"".into(),
                ));
            }
            if matches!(apply, RuleApply::ModelDecision | RuleApply::Manual)
                && rule.description.as_deref().is_none_or(|text| text.trim().is_empty())
            {
                return Err(fault(
                    "instructions",
                    name,
                    "`description` is required with apply = \"model-decision\" or \"manual\""
                        .into(),
                ));
            }
            check_agents("instructions", name, &rule.agents)?;
        }
        unique(
            "instructions",
            self.instructions.iter().map(|r| r.name.as_str()).collect(),
        )?;

        for subagent in self.subagents {
            let name = subagent.name.as_str();
            validate_item_name(name).map_err(|problem| fault("subagents", name, problem))?;
            if subagent.description.trim().is_empty() {
                return Err(fault(
                    "subagents",
                    name,
                    "description must not be empty".into(),
                ));
            }
            match (&subagent.prompt, &subagent.prompt_file) {
                (Some(_), None) => {}
                (None, Some(path)) => {
                    crate::payload::validate_path(path).map_err(|error| {
                        fault(
                            "subagents",
                            name,
                            format!("prompt_file = '{path}': {error}"),
                        )
                    })?;
                }
                _ => {
                    return Err(fault(
                        "subagents",
                        name,
                        "exactly one of `prompt` and `prompt_file` is required".into(),
                    ));
                }
            }
            for tool in subagent.tools.iter().chain(&subagent.disallowed_tools) {
                parse_neutral_tool(tool).map_err(|problem| fault("subagents", name, problem))?;
            }
            check_agents("subagents", name, &subagent.agents)?;
        }
        unique(
            "subagents",
            self.subagents.iter().map(|s| s.name.as_str()).collect(),
        )?;

        for hook in self.hooks {
            let id = hook.id.as_str();
            validate_hook_id(id).map_err(|problem| fault("hooks", id, problem))?;
            if hook_command_is_empty(&hook.command) {
                return Err(fault("hooks", id, "the command is empty".into()));
            }
            if let Some(matcher) = &hook.matcher {
                if !hook.event.is_tool_event() {
                    return Err(fault(
                        "hooks",
                        id,
                        "a matcher applies only to the tool events".into(),
                    ));
                }
                validate_hook_matcher(matcher).map_err(|problem| fault("hooks", id, problem))?;
            }
            check_agents("hooks", id, &hook.agents)?;
        }
        unique("hooks", self.hooks.iter().map(|h| h.id.as_str()).collect())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! Pure parse/validate tests of the four pieces; no mocks, no I/O.
    use crate::ExtensionManifest;

    fn parse(extra: &str) -> Result<ExtensionManifest, String> {
        let text =
            format!("name = \"pieces\"\nversion = \"1.0.0\"\ndescription = \"pieces\"\n{extra}");
        let manifest: ExtensionManifest = toml::from_str(&text).map_err(|e| e.to_string())?;
        manifest.validate().map_err(|e| e.to_string())?;
        Ok(manifest)
    }

    #[test]
    fn the_four_pieces_parse_and_validate() {
        let manifest = parse(
            r#"
[[commands]]
name = "git:summary"
description = "Summarise the branch"
prompt = "Summarise $ARGUMENTS"

[[instructions]]
name = "style"
text = "Use tabs."
apply = "paths"
paths = ["src/**"]

[[subagents]]
name = "reviewer"
description = "Reviews code"
prompt = "You review."
tools = ["read", "search"]

[[hooks]]
id = "fmt"
event = "post-tool-use"
matcher = "edit"
command = ["just", "fmt"]
"#,
        )
        .unwrap();
        assert_eq!(manifest.commands[0].name, "git:summary");
        assert_eq!(manifest.instructions[0].paths, vec!["src/**".to_string()]);
        assert_eq!(manifest.subagents[0].tools.len(), 2);
        assert_eq!(manifest.hooks[0].id, "fmt");
        assert!(manifest.affects_sessions(), "the pieces affect sessions");
        assert!(manifest.is_privileged(), "a hook is code-bearing");
    }

    #[test]
    fn unknown_fields_are_refused() {
        let error =
            parse("[[commands]]\nname = \"x\"\ndescription = \"d\"\nprompt = \"p\"\ntypo = 1\n")
                .unwrap_err();
        assert!(error.contains("typo"), "{error}");
    }

    #[test]
    fn a_bad_template_is_refused_naming_the_item() {
        let error =
            parse("[[commands]]\nname = \"review\"\ndescription = \"d\"\nprompt = \"$file\"\n")
                .unwrap_err();
        assert!(error.contains("[[commands]] 'review'"), "{error}");
        assert!(error.contains("unknown placeholder"), "{error}");
    }

    #[test]
    fn prompt_and_prompt_file_are_exclusive_and_the_file_stays_inside() {
        let both = parse(
            "[[commands]]\nname = \"a\"\ndescription = \"d\"\nprompt = \"p\"\nprompt_file = \"a.md\"\n",
        )
        .unwrap_err();
        assert!(both.contains("exactly one"), "{both}");
        let escape =
            parse("[[commands]]\nname = \"a\"\ndescription = \"d\"\nprompt_file = \"../a.md\"\n")
                .unwrap_err();
        assert!(escape.contains("prompt_file"), "{escape}");
    }

    #[test]
    fn duplicate_names_and_matchers_on_non_tool_events_are_refused() {
        let duplicate = parse(
            "[[commands]]\nname = \"a\"\ndescription = \"d\"\nprompt = \"p\"\n\
             [[commands]]\nname = \"a\"\ndescription = \"d\"\nprompt = \"q\"\n",
        )
        .unwrap_err();
        assert!(duplicate.contains("twice"), "{duplicate}");
        let matcher = parse(
            "[[hooks]]\nid = \"h\"\nevent = \"session-start\"\nmatcher = \"edit\"\ncommand = \"x\"\n",
        )
        .unwrap_err();
        assert!(matcher.contains("tool events"), "{matcher}");
    }

    #[test]
    fn a_shell_command_makes_the_extension_privileged_and_a_plain_one_does_not() {
        let plain =
            parse("[[commands]]\nname = \"a\"\ndescription = \"d\"\nprompt = \"$ARGUMENTS\"\n")
                .unwrap();
        assert!(!plain.is_privileged());
        let shell =
            parse("[[commands]]\nname = \"a\"\ndescription = \"d\"\nprompt = \"!{git status}\"\n")
                .unwrap();
        assert!(shell.is_privileged());
    }

    #[test]
    fn the_implicit_extension_name_is_reserved() {
        let text = "name = \"agent-config\"\nversion = \"1.0.0\"\ndescription = \"x\"\n";
        let manifest: ExtensionManifest = toml::from_str(text).unwrap();
        let error = manifest.validate().unwrap_err().to_string();
        assert!(error.contains("reserved"), "{error}");
        assert!(error.contains("agent-config"), "{error}");
    }
}
