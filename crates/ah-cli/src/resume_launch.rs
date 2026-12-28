// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The resume argv of an agent upgrade (`specs/Live-Upgrades.md` § Stop and
//! resume, step 4).
//!
//! A recorded launch's runner runs `ah <agent> --no-record …` as its command.
//! To resume the conversation under a new runner, that command is run again
//! with the launch's initial prompt left out (so nothing is submitted twice)
//! and the agent's own resume option after `--`: `ah <agent> … -- --resume
//! <id>`. What counts as the prompt is not guessed from the text: the launch
//! is walked with the `ah <agent>` command's own clap definition, so the
//! positional `prompt`, `--prompt` and `--prompt-file` are found where clap
//! would find them
//! and an option's value that looks like a prompt is not mistaken for one.
//!
//! The agent's resume arguments are the recovery capability registry's
//! (`ah_recovery_capability`, `LaunchRecipe::passthrough_args`): `--resume
//! <id>` for Claude Code, `resume <id>` for Codex, `--resume --session-id
//! <id>` for goose. An agent the registry has no native resume recipe for is
//! refused, so the upgrade aborts before it fences.
//!
//! This lives in `ah-cli` because the definition does; the runner, which is
//! lower in the crate graph, is handed [`resume_args`] as a function pointer
//! (`ah_tui::runner_handover::ResumeLaunchFn`).

use clap::CommandFactory;

use crate::agent_launchers::{separate_values_taken, subcommand_path_end};

/// The arguments of the resumed launch: `args` (the runner's command line
/// after the `ah` program, as the launch was started with it) without the
/// launch's initial prompt, followed by the agent's resume of
/// `native_session_id` after the `--`, which is added when the launch had
/// none.
///
/// # Errors
///
/// A description of why `args` is not an `ah <agent> --no-record` launch this
/// can resume: the first word is no agent launcher, the launch is not the
/// unrecorded child of a runner, or the agent has no native resume recipe
/// that can take `native_session_id`.
pub fn resume_args(args: &[String], native_session_id: &str) -> Result<Vec<String>, String> {
    let args = args.to_vec();
    let id = native_session_id.to_string();
    // Building the whole `Cli` command takes more stack than a launch's
    // future leaves (see `agent_launchers::build_no_record_command_from_args_at`),
    // so it is built on a thread with the entrypoint's stack.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("ah-resume-argv".to_string())
            .stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .spawn_scoped(scope, || {
                resume_args_with(&<crate::Cli as CommandFactory>::command(), &args, &id)
            })
            .map_err(|error| format!("could not start the argument parser: {error}"))?
            .join()
            .map_err(|_| "the argument parser panicked".to_string())?
    })
}

/// The sandbox the launch `args` (the runner's command line after the `ah`
/// program) runs its agent in: its `--sandbox-type` when the sandbox is on,
/// `None` when `--no-sandbox` or a native bypass flag (before or after `--`)
/// turns it off. The launch is parsed with the `ah` command's own definition,
/// as the launch itself was, so the answer is the launch's own
/// ([`crate::common_agent_flags::CommonAgentFlags::launches_sandboxed`]).
///
/// # Errors
///
/// A description of why `args` is not an `ah <agent>` launch whose flags
/// can be read.
pub fn launch_sandbox(args: &[String]) -> Result<Option<String>, String> {
    let args = args.to_vec();
    // On a thread with the entrypoint's stack, as in `resume_args`.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("ah-launch-sandbox".to_string())
            .stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .spawn_scoped(scope, || {
                launch_sandbox_with(&<crate::Cli as CommandFactory>::command(), &args)
            })
            .map_err(|error| format!("could not start the argument parser: {error}"))?
            .join()
            .map_err(|_| "the argument parser panicked".to_string())?
    })
}

/// [`launch_sandbox`] against `command`, the `ah` command definition.
fn launch_sandbox_with(command: &clap::Command, args: &[String]) -> Result<Option<String>, String> {
    let matches = command
        .clone()
        .try_get_matches_from(std::iter::once("ah".to_string()).chain(args.iter().cloned()))
        .map_err(|error| format!("the runner's command does not parse: {error}"))?;
    let mut word = None;
    let mut leaf = &matches;
    while let Some((name, sub)) = leaf.subcommand() {
        word = Some(name);
        leaf = sub;
    }
    let word =
        word.ok_or_else(|| "the runner's command is not an `ah <agent>` launch".to_string())?;
    let agent = word
        .parse::<ah_domain_types::AgentSoftware>()
        .map_err(|_| format!("`{word}` is not an agent launcher"))?;
    let common =
        <crate::common_agent_flags::CommonAgentFlags as clap::FromArgMatches>::from_arg_matches(
            leaf,
        )
        .map_err(|error| format!("`{word}` takes no agent launcher flags: {error}"))?;
    let extra_args: Vec<String> = leaf
        .try_get_many::<String>("extra_args")
        .ok()
        .flatten()
        .map(|values| values.cloned().collect())
        .unwrap_or_default();
    Ok(common.requested_sandbox_profile(agent, &extra_args))
}

/// [`resume_args`] against `command`, the `ah` command definition.
fn resume_args_with(
    command: &clap::Command,
    args: &[String],
    native_session_id: &str,
) -> Result<Vec<String>, String> {
    let end = subcommand_path_end(command, args, 1)
        .ok_or_else(|| "the runner's command is not an `ah <agent>` launch".to_string())?;
    let word = &args[end - 1];
    // `build` propagates the global options into every subcommand, so a global
    // given after the agent word is recognised as the option it is.
    let mut built = command.clone();
    built.build();
    let launcher = built
        .find_subcommand(word)
        .filter(|sub| sub.get_arguments().any(|arg| arg.get_id() == "prompt_file"))
        .ok_or_else(|| format!("`{word}` is not an agent launcher"))?;

    let mut kept: Vec<String> = args[..end].to_vec();
    let mut index = end;
    let mut separated = false;
    let mut recorded_seen = false;
    while index < args.len() {
        let token = args[index].as_str();
        if token == "--" {
            kept.push(token.to_string());
            // The agent's own arguments stay, except any selection of a
            // conversation: the launch of a runner that was itself started by
            // a hand-over carries a resume, and two selections would leave
            // the agent to pick.
            kept.extend(without_conversation_selection(&args[index + 1..]));
            separated = true;
            break;
        }
        if let Some(long) = token.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or(long);
            let argument = launcher.get_arguments().find(|argument| {
                argument.get_long() == Some(name)
                    || argument.get_all_aliases().is_some_and(|aliases| aliases.contains(&name))
            });
            let takes = if long.contains('=') {
                0
            } else {
                argument.map_or(0, separate_values_taken)
            };
            let span = (1 + takes).min(args.len() - index);
            if name == "no-record" {
                recorded_seen = true;
            }
            if argument.is_some_and(|argument| {
                argument.get_id() == "prompt_file" || argument.get_id() == "prompt_text"
            }) {
                // The launch's prompt, from a file or as `--prompt`: not
                // submitted again.
            } else {
                kept.extend_from_slice(&args[index..index + span]);
            }
            index += span;
        } else if token.len() > 1 && token.starts_with('-') {
            let mut span = 1;
            for (offset, short) in token[1..].char_indices() {
                let Some(argument) = launcher.get_arguments().find(|argument| {
                    argument.get_short() == Some(short)
                        || argument
                            .get_all_short_aliases()
                            .is_some_and(|aliases| aliases.contains(&short))
                }) else {
                    break;
                };
                if argument.get_action().takes_values() {
                    if 1 + offset + short.len_utf8() == token.len() {
                        span += separate_values_taken(argument);
                    }
                    break;
                }
            }
            let span = span.min(args.len() - index);
            kept.extend_from_slice(&args[index..index + span]);
            index += span;
        } else {
            // The positional prompt: not submitted again.
            index += 1;
        }
    }
    if !recorded_seen {
        return Err(
            "the launch is not the unrecorded child of a runner (`--no-record`): resuming it \
             would start a recorder of its own"
                .to_string(),
        );
    }
    let resume = agent_resume_args(word, native_session_id)?;
    if !separated {
        kept.push("--".to_string());
    }
    kept.extend(resume);
    Ok(kept)
}

/// The resume of `native_session_id` that the `ah <launcher>` command hands
/// its agent after `--`: the registry recipe of the agent the launcher word
/// names (canonicalised by `ah_recovery_capability::canonical_software`, the
/// one name rule of every policy-selecting path).
fn agent_resume_args(launcher: &str, native_session_id: &str) -> Result<Vec<String>, String> {
    let software = ah_recovery_capability::canonical_software(launcher)
        .map_err(|refusal| format!("`{launcher}` names no resumable agent: {refusal}"))?;
    ah_recovery_capability::registry()
        .native_resume(software)
        .map_err(|refusal| format!("`{launcher}` cannot be resumed: {refusal}"))?
        .passthrough_args(native_session_id)
        .map_err(|error| {
            format!("`{launcher}` cannot resume session {native_session_id:?}: {error}")
        })
}

/// `agent_args` without the options that choose which conversation the agent
/// continues (Claude Code's `--resume [id]`/`-r [id]`, `--continue`/`-c`,
/// `--session-id <id>`, `--fork-session`, `--from-pr [value]`;
/// <https://code.claude.com/docs/en/cli-reference>): the resume this module
/// adds is to be the only selection, and a fork or a pinned id would
/// contradict it. `--resume` takes an optional value, so the word after it is
/// its value only when it does not start with `-`; anything else stays.
fn without_conversation_selection(agent_args: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut rest = agent_args.iter().peekable();
    while let Some(argument) = rest.next() {
        let name = argument.split('=').next().unwrap_or(argument);
        match name {
            "--continue" | "-c" | "--fork-session" => {}
            "--resume" | "-r" | "--session-id" | "--from-pr" => {
                let attached = argument.contains('=');
                if !attached && rest.peek().is_some_and(|next| !next.starts_with('-')) {
                    rest.next();
                }
            }
            _ => kept.push(argument.clone()),
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    const ID: &str = "0b7e6c1e-aaaa-bbbb-cccc-123456789abc";

    /// A launcher's sandbox is on by default: a launch that does not turn it
    /// off runs in one, of the type it names, and the hand-over must know.
    #[test]
    fn a_launch_runs_in_a_sandbox_unless_a_flag_turns_it_off() {
        let sandbox = |words: &[&str]| launch_sandbox(&argv(words)).unwrap();
        assert_eq!(
            sandbox(&["claude", "--no-record", "--cwd", "/ws", "fix it"]),
            Some("local".to_string())
        );
        assert_eq!(
            sandbox(&["claude", "--no-record", "--sandbox-type", "vm", "fix it"]),
            Some("vm".to_string())
        );
        assert_eq!(
            sandbox(&["--config", "/c.toml", "codex", "--no-record", "go"]),
            Some("local".to_string())
        );
        assert_eq!(
            sandbox(&["claude", "--no-record", "--no-sandbox", "fix it"]),
            None
        );
        assert_eq!(
            sandbox(&["claude", "--no-record", "--dangerously-skip-permissions"]),
            None
        );
        assert_eq!(
            sandbox(&[
                "claude",
                "--no-record",
                "--",
                "--dangerously-skip-permissions"
            ]),
            None
        );
    }

    /// A command that is no agent launch cannot be judged, and says so.
    #[test]
    fn a_command_that_is_no_agent_launch_has_no_sandbox_answer() {
        assert!(launch_sandbox(&argv(&["session", "list"])).is_err());
        assert!(launch_sandbox(&argv(&["--not-an-option"])).is_err());
    }

    /// A runner asks whether its launch can be resumed with a probe id before
    /// it knows the agent's own; every agent's id format must accept it, or
    /// that agent's runner can never be replaced.
    #[test]
    fn the_runners_resume_probe_id_is_accepted_by_every_agents_id_format() {
        let probe = ah_tui::runner_handover::RESUME_PROBE_NATIVE_ID;
        for entry in ah_recovery_capability::registry().entries() {
            assert_eq!(
                entry.identity.format.validate(probe),
                Ok(()),
                "the id format of {:?}",
                entry.key
            );
        }
        resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "--cwd",
                "/ws",
                "fix the failing test",
            ]),
            probe,
        )
        .expect("a Claude Code launch can be resumed with the probe id");
    }

    /// The runner's command is the unrecorded child of the launch; resuming it
    /// drops the positional prompt and adds the resume option after `--`.
    #[test]
    fn the_positional_prompt_is_dropped_and_the_resume_option_follows_a_separator() {
        let resumed = resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--cwd",
                "/ws",
                "fix the failing test",
            ]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&[
                "claude",
                "--no-record",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--cwd",
                "/ws",
                "--",
                "--resume",
                ID
            ])
        );
    }

    #[test]
    fn a_prompt_file_is_dropped_with_its_path_in_either_spelling() {
        let spaced = resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "--prompt-file",
                "/tmp/p.txt",
                "--cwd",
                "/ws",
            ]),
            ID,
        )
        .unwrap();
        assert_eq!(
            spaced,
            argv(&[
                "claude",
                "--no-record",
                "--cwd",
                "/ws",
                "--",
                "--resume",
                ID
            ])
        );
        let joined = resume_args(
            &argv(&["claude", "--no-record", "--prompt-file=/tmp/p.txt"]),
            ID,
        )
        .unwrap();
        assert_eq!(
            joined,
            argv(&["claude", "--no-record", "--", "--resume", ID])
        );
    }

    /// A prompt passed as `--prompt`, in either spelling and whatever its
    /// text, is the launch's prompt too: it is not submitted again.
    #[test]
    fn a_prompt_option_is_dropped_in_either_spelling() {
        for prompt in ["fix the failing test", "--no-sandbox", "--"] {
            let joined = resume_args(
                &argv(&[
                    "claude",
                    "--no-record",
                    &format!("--prompt={prompt}"),
                    "--cwd",
                    "/ws",
                ]),
                ID,
            )
            .unwrap();
            assert_eq!(
                joined,
                argv(&[
                    "claude",
                    "--no-record",
                    "--cwd",
                    "/ws",
                    "--",
                    "--resume",
                    ID
                ]),
                "prompt {prompt:?}"
            );
        }
        let spaced = resume_args(
            &argv(&["claude", "--no-record", "--prompt", "fix the failing test"]),
            ID,
        )
        .unwrap();
        assert_eq!(
            spaced,
            argv(&["claude", "--no-record", "--", "--resume", ID])
        );
    }

    /// Arguments after `--` are the agent's and stay; the resume option comes
    /// after them, in the same agent argument list.
    #[test]
    fn arguments_after_the_separator_stay_and_the_resume_option_is_appended() {
        let resumed = resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "do it",
                "--",
                "--model",
                "opus",
                "--verbose",
            ]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&[
                "claude",
                "--no-record",
                "--",
                "--model",
                "opus",
                "--verbose",
                "--resume",
                ID
            ])
        );
    }

    /// A word after `--` that looks like a prompt is the agent's, not ours.
    #[test]
    fn a_positional_after_the_separator_is_not_the_prompt() {
        let resumed = resume_args(
            &argv(&["claude", "--no-record", "--", "some agent arg"]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&[
                "claude",
                "--no-record",
                "--",
                "some agent arg",
                "--resume",
                ID
            ])
        );
    }

    /// An option's value is not a prompt, whatever it looks like.
    #[test]
    fn an_option_value_is_not_mistaken_for_the_prompt() {
        let resumed = resume_args(
            &argv(&["claude", "--no-record", "--cwd", "fix", "the real prompt"]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&[
                "claude",
                "--no-record",
                "--cwd",
                "fix",
                "--",
                "--resume",
                ID
            ])
        );
    }

    /// Global options before the agent word are found by the definition, not
    /// by position; Codex resumes with its `resume <id>` subcommand, the
    /// registry's recipe, not Claude Code's option.
    #[test]
    fn global_options_before_the_agent_word_stay() {
        let resumed = resume_args(
            &argv(&["--config", "/c.toml", "codex", "--no-record", "go"]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&[
                "--config",
                "/c.toml",
                "codex",
                "--no-record",
                "--",
                "resume",
                ID
            ])
        );
    }

    /// Each agent gets its own registry recipe after `--`; an agent with no
    /// native resume recipe is refused instead of handed `--resume`.
    #[test]
    fn each_agent_gets_its_registry_resume_and_one_without_is_refused() {
        for (agent, expected) in [
            ("goose", vec!["--resume", "--session-id", ID]),
            ("opencode", vec!["--session", ID]),
            ("qwen", vec!["-r", ID]),
            ("agy", vec![&format!("--conversation={ID}") as &str]),
            ("amp", vec!["threads", "continue", ID]),
        ] {
            let resumed = resume_args(&argv(&[agent, "--no-record"]), ID).unwrap();
            let mut want = argv(&[agent, "--no-record", "--"]);
            want.extend(argv(&expected));
            assert_eq!(resumed, want, "{agent}");
        }
        let refused = resume_args(&argv(&["cursor-gui", "--no-record"]), ID);
        assert!(refused.is_err(), "{refused:?}");
        let claude_needs_a_uuid = resume_args(&argv(&["claude", "--no-record"]), "not-a-uuid");
        assert!(claude_needs_a_uuid.is_err(), "{claude_needs_a_uuid:?}");
    }

    /// Codex and Grok resume with their registry recipes: `codex resume <id>`,
    /// a subcommand whose id is positional (codex rust-v0.165.0,
    /// `codex-rs/cli/src/main.rs:359-364`, `ResumeCommand::session_id`), with
    /// the launch's prompt dropped, and `grok --resume <id>`.
    #[test]
    fn codex_and_grok_resume_by_their_registry_recipes() {
        let codex = resume_args(&argv(&["codex", "--no-record", "go"]), ID).unwrap();
        assert_eq!(codex, argv(&["codex", "--no-record", "--", "resume", ID]));
        let grok = resume_args(&argv(&["grok", "--no-record"]), ID).unwrap();
        assert_eq!(grok, argv(&["grok", "--no-record", "--", "--resume", ID]));
    }

    /// The launch of a runner started by an earlier hand-over already resumes
    /// a conversation: that resume is replaced, not repeated.
    #[test]
    fn an_earlier_resume_is_replaced_not_repeated() {
        let resumed = resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "--",
                "--resume",
                "old-id",
                "--verbose",
                "--resume=older",
            ]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&["claude", "--no-record", "--", "--verbose", "--resume", ID])
        );
    }

    /// `--resume` takes an optional value: one that is followed by another
    /// option has none, and that option is the agent's and stays.
    #[test]
    fn a_resume_without_a_value_does_not_swallow_the_next_option() {
        let resumed = resume_args(
            &argv(&["claude", "--no-record", "--", "--resume", "--verbose"]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&["claude", "--no-record", "--", "--verbose", "--resume", ID])
        );
        let with_value = resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "--",
                "--resume",
                "old",
                "--verbose",
            ]),
            ID,
        )
        .unwrap();
        assert_eq!(
            with_value,
            argv(&["claude", "--no-record", "--", "--verbose", "--resume", ID])
        );
    }

    /// Every agent option that picks which conversation a launch continues is
    /// removed, so the one resume the runner adds is the only selection:
    /// `--continue`/`-c`, `-r`, `--session-id` and `--fork-session` would
    /// otherwise contradict it or fork the conversation.
    #[test]
    fn every_option_that_selects_a_conversation_is_removed() {
        let resumed = resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "--",
                "--continue",
                "-c",
                "--fork-session",
                "--session-id",
                "abc",
                "--session-id=def",
                "-r",
                "old",
                "--resume=older",
                "--model",
                "opus",
            ]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&[
                "claude",
                "--no-record",
                "--",
                "--model",
                "opus",
                "--resume",
                ID
            ])
        );
    }

    /// `--from-pr` resumes a session linked to a pull request: it selects a
    /// conversation too, and goes with the others.
    #[test]
    fn from_pr_is_dropped_with_its_optional_value() {
        let resumed = resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "--",
                "--from-pr",
                "123",
                "--verbose",
            ]),
            ID,
        )
        .unwrap();
        assert_eq!(
            resumed,
            argv(&["claude", "--no-record", "--", "--verbose", "--resume", ID])
        );
        let bare = resume_args(
            &argv(&[
                "claude",
                "--no-record",
                "--",
                "--from-pr",
                "--verbose",
                "--from-pr=7",
            ]),
            ID,
        )
        .unwrap();
        assert_eq!(
            bare,
            argv(&["claude", "--no-record", "--", "--verbose", "--resume", ID])
        );
    }

    #[test]
    fn a_launch_without_a_prompt_only_gains_the_resume_option() {
        let resumed = resume_args(&argv(&["claude", "--no-record"]), ID).unwrap();
        assert_eq!(
            resumed,
            argv(&["claude", "--no-record", "--", "--resume", ID])
        );
    }

    /// Only the unrecorded child of a runner can be resumed: anything else is
    /// refused with a reason, so the upgrade aborts before it fences.
    #[test]
    fn what_is_not_an_unrecorded_agent_launch_is_refused() {
        for (args, why) in [
            (argv(&["session", "list"]), "not an agent launcher"),
            (
                argv(&["claude", "do it"]),
                "recorded launch: it would start a runner of its own",
            ),
            (argv(&[]), "empty"),
            (argv(&["--no-record"]), "no agent word"),
            (argv(&["agent", "record", "--no-record"]), "not a launcher"),
        ] {
            assert!(
                resume_args(&args, ID).is_err(),
                "{args:?} ({why}) must be refused"
            );
        }
    }
}
