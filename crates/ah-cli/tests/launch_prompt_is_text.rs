// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch that Agent Harbor builds for a task passes the task's prompt on as
//! text: whatever the prompt says, the launched command reads it as its
//! prompt, and the sandbox selection, model and other options of the launch
//! are the ones the builder chose.
//!
//! The command is the one the REST executor runs
//! (`AgentExecutor::prepare_launch_command`: the recorder, then the agent
//! command after its `--`), and it is read by the real `ah` argument parser
//! (`ah_cli::Cli`). Nothing is started.

use ah_core::WorkingCopyMode;
use ah_core::agent_executor::{AgentExecutionConfig, AgentExecutor};
use ah_domain_types::AgentSoftware;
use clap::{ArgMatches, CommandFactory};

/// Prompts that must each arrive as written, the last an ordinary one.
const PROMPTS: &[&str] = &[
    "--",
    "--no-sandbox",
    "--model=x",
    "--sandbox-profile=disabled",
    "-p",
    "-x",
    "fix the failing test",
];

const MODEL: &str = "test-model";

/// The agent command of the launch the REST executor builds for `agent_type`
/// with `prompt` and the extra arguments `extra` (the session's sandbox
/// selection, ...), with `ah` as its program name.
fn launch(agent_type: &str, prompt: &str, extra: &[&str]) -> Vec<String> {
    let executor = AgentExecutor::new(AgentExecutionConfig {
        config_file: None,
        mcp_config_path: None,
        recording_disabled: false,
    });
    let extra: Vec<String> = extra.iter().map(ToString::to_string).collect();
    let full = executor
        .prepare_launch_command(
            "session-1",
            agent_type,
            MODEL,
            prompt,
            WorkingCopyMode::InPlace,
            Some(std::path::Path::new("/w/repo")),
            None,
            None,
            None,
            &[],
            &extra,
            true,
        )
        .expect("the launch is built");
    // The recorder runs the agent command it is given after its `--`.
    let separator = full.iter().position(|arg| arg == "--").expect("the recorder's `--`");
    let mut inner = vec!["ah".to_string()];
    inner.extend(full[separator + 2..].iter().cloned());
    inner
}

/// The matches of the innermost subcommand of `argv`, parsed on the stack
/// `ah` itself parses on.
fn parsed(argv: &[String]) -> Result<ArgMatches, clap::Error> {
    let argv = argv.to_vec();
    ah_cli::on_ah_main_stack(move || {
        let mut matches = ah_cli::Cli::command().try_get_matches_from(argv)?;
        while let Some((_, sub)) = matches.subcommand() {
            let sub = sub.clone();
            matches = sub;
        }
        Ok(matches)
    })
}

fn string(matches: &ArgMatches, id: &str) -> Option<String> {
    matches.try_get_one::<String>(id).ok().flatten().cloned()
}

/// What the launched command took as its prompt.
fn prompt_of(matches: &ArgMatches) -> Option<String> {
    string(matches, "prompt").or_else(|| string(matches, "prompt_text"))
}

/// The launch's sandbox selection, as the parser read it.
fn selection_of(matches: &ArgMatches) -> (Option<String>, bool, Option<String>) {
    (
        string(matches, "sandbox_profile"),
        matches
            .try_get_one::<bool>("no_sandbox")
            .ok()
            .flatten()
            .copied()
            .unwrap_or(false),
        string(matches, "sandbox"),
    )
}

fn passthrough_of(matches: &ArgMatches) -> Vec<String> {
    matches
        .try_get_many::<String>("extra_args")
        .ok()
        .flatten()
        .map(|values| values.cloned().collect())
        .unwrap_or_default()
}

/// Every check for one built command: the prompt arrives as written, and the
/// selection, model and passthrough arguments are the builder's.
fn assert_prompt_is_text(
    what: &str,
    agent_type: &str,
    extra: &[&str],
    expected_selection: (Option<String>, bool, Option<String>),
) {
    for prompt in PROMPTS {
        let argv = launch(agent_type, prompt, extra);
        let matches = parsed(&argv).unwrap_or_else(|error| {
            panic!("{what}: prompt {prompt:?} is refused: {error}\nargv={argv:?}")
        });
        assert_eq!(
            prompt_of(&matches).as_deref(),
            Some(*prompt),
            "{what}: prompt {prompt:?} must arrive as the prompt; argv={argv:?}"
        );
        assert_eq!(
            selection_of(&matches),
            expected_selection,
            "{what}: prompt {prompt:?} must leave the sandbox selection as built; argv={argv:?}"
        );
        assert_eq!(
            string(&matches, "model").as_deref(),
            Some(MODEL),
            "{what}: prompt {prompt:?} must leave the model as built; argv={argv:?}"
        );
        assert!(
            passthrough_of(&matches).is_empty(),
            "{what}: prompt {prompt:?} must not hand arguments to the agent's own command line; argv={argv:?}"
        );
    }
}

fn launchers() -> Vec<&'static str> {
    let launchers: Vec<&'static str> = AgentSoftware::all()
        .iter()
        .filter(|software| software.has_direct_launcher())
        .map(|software| software.cli_arg())
        .collect();
    assert!(launchers.len() > 10, "the direct launchers: {launchers:?}");
    launchers
}

#[test]
fn every_direct_launcher_takes_the_prompt_as_text_with_a_named_profile() {
    for agent in launchers() {
        assert_prompt_is_text(
            agent,
            agent,
            &["--sandbox-profile", "devcontainer"],
            (Some("devcontainer".to_string()), false, None),
        );
    }
}

#[test]
fn every_direct_launcher_takes_the_prompt_as_text_with_the_default_profile() {
    for agent in launchers() {
        assert_prompt_is_text(agent, agent, &[], (None, false, None));
    }
}

#[test]
fn agent_start_and_acp_client_take_the_prompt_as_text() {
    // `ah agent start --agent <type>`, for an agent with no launcher of its own.
    assert_prompt_is_text(
        "ah agent start",
        "cloud-codex",
        &["--sandbox-profile", "devcontainer"],
        (Some("devcontainer".to_string()), false, None),
    );
    // `ah acp client`.
    assert_prompt_is_text(
        "ah acp client",
        "acp",
        &[
            "--acp-agent-cmd",
            "mock-agent",
            "--sandbox-profile",
            "devcontainer",
        ],
        (Some("devcontainer".to_string()), false, None),
    );
}

/// `ah acp client` runs its agent through `ah tui acp-client`, which the ACP
/// adapter's launch builds; that command takes the prompt as text too.
#[cfg(unix)]
#[tokio::test]
async fn the_acp_bridge_command_of_a_launch_takes_the_prompt_as_text() {
    use ah_agents::{AgentExecutor as _, AgentLaunchConfig};
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::tempdir().expect("tempdir");
    let binary = temp.path().join("acp-agent");
    std::fs::write(&binary, "#!/bin/sh\necho 0.1.0\n").expect("write the agent stand-in");
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
        .expect("make the agent stand-in executable");
    let agent = ah_agents::acp::AcpAgent::with_binary(&binary);
    for prompt in PROMPTS {
        let config = AgentLaunchConfig::new(temp.path())
            .acp_binary(binary.clone())
            .prompt(*prompt)
            .model(MODEL);
        let command = agent.prepare_launch(config).await.expect("the bridge command");
        let mut argv = vec!["ah".to_string()];
        argv.extend(command.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()));
        let matches = parsed(&argv)
            .unwrap_or_else(|error| panic!("prompt {prompt:?} is refused: {error}\nargv={argv:?}"));
        assert_eq!(
            prompt_of(&matches).as_deref(),
            Some(*prompt),
            "prompt {prompt:?} must arrive as the prompt; argv={argv:?}"
        );
        assert_eq!(
            string(&matches, "model").as_deref(),
            Some(MODEL),
            "prompt {prompt:?} must leave the model as built; argv={argv:?}"
        );
    }
}
