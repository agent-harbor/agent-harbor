// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager session's agent and model. `choose_session_agent`'s own cells
//! stay with `ah session new` (`crates/ah-cli/src/session_cmd.rs`). No mocks:
//! "installed" is a plain predicate, as in production.

use super::*;
use serde_json::json;

fn everything(_: AgentSoftware) -> bool {
    true
}

fn nothing(_: AgentSoftware) -> bool {
    false
}

fn only_claude(agent: AgentSoftware) -> bool {
    agent == AgentSoftware::Claude
}

fn choice(agent: AgentSoftware, model: Option<&str>) -> ManagerAgentChoice {
    ManagerAgentChoice {
        agent,
        model: model.map(str::to_string),
    }
}

/// Codex first (with a model), then Claude (with its own model).
fn two_defaults() -> serde_json::Value {
    json!({"default-agents": [
        {"agent": {"software": "codex"}, "model": "gpt-5.5"},
        {"software": "claude", "model": "opus"},
    ]})
}

/// Unset, `manager.agent` is the first installed `default-agents` entry and
/// `manager.model` that entry's model, as `ah session new` resolves it.
///
/// @tag inbox-prioritization
/// @spec specs/Configuration.md#manager-section
#[test]
fn test_manager_agent_defaults_to_the_first_installed_default_agent() {
    assert_eq!(
        choose_manager_agent(None, None, &two_defaults(), &everything),
        Ok(choice(AgentSoftware::Codex, Some("gpt-5.5")))
    );
    // The first entry is not installed: the second, with its own model.
    assert_eq!(
        choose_manager_agent(None, None, &two_defaults(), &only_claude),
        Ok(choice(AgentSoftware::Claude, Some("opus")))
    );
    // An entry without a model (or with the `default` sentinel): the agent's
    // own default.
    let bare = json!({"default-agents": [{"software": "claude"}]});
    assert_eq!(
        choose_manager_agent(None, None, &bare, &everything),
        Ok(choice(AgentSoftware::Claude, None))
    );
    let sentinel = json!({"default-agents": [{"software": "claude", "model": "default"}]});
    assert_eq!(
        choose_manager_agent(None, None, &sentinel, &everything),
        Ok(choice(AgentSoftware::Claude, None))
    );
}

/// `manager.model` overrides the default entry's model, with or without
/// `manager.agent`.
///
/// @tag inbox-prioritization
/// @spec specs/Configuration.md#manager-section
#[test]
fn test_manager_model_overrides_the_default_entrys_model() {
    assert_eq!(
        choose_manager_agent(None, Some("gpt-5.5-mini"), &two_defaults(), &everything),
        Ok(choice(AgentSoftware::Codex, Some("gpt-5.5-mini")))
    );
    assert_eq!(
        choose_manager_agent(Some("claude"), Some("sonnet"), &two_defaults(), &everything),
        Ok(choice(AgentSoftware::Claude, Some("sonnet")))
    );
    // A blank value is no value.
    assert_eq!(
        choose_manager_agent(None, Some("  "), &two_defaults(), &everything),
        Ok(choice(AgentSoftware::Codex, Some("gpt-5.5")))
    );
}

/// `manager.agent` is spelled as `--agent` spells it and needs no
/// `default-agents` at all. Set, it chose no entry, so without
/// `manager.model` the model is the agent's own default, even when an entry
/// for that agent names one.
///
/// @tag inbox-prioritization
/// @spec specs/Configuration.md#manager-section
#[test]
fn test_manager_agent_is_read_as_the_agent_flag_spells_it() {
    let nothing_configured = json!({});
    assert_eq!(
        choose_manager_agent(Some("claude-code"), None, &nothing_configured, &everything),
        Ok(choice(AgentSoftware::Claude, None))
    );
    assert_eq!(
        choose_manager_agent(
            Some("claude@latest"),
            None,
            &nothing_configured,
            &everything
        ),
        Ok(choice(AgentSoftware::Claude, None))
    );
    assert_eq!(
        choose_manager_agent(Some("claude"), None, &two_defaults(), &everything),
        Ok(choice(AgentSoftware::Claude, None))
    );
    assert!(matches!(
        choose_manager_agent(Some("notanagent"), None, &two_defaults(), &everything),
        Err(NoManagerAgent::Invalid(NoSessionAgent::Unknown { .. }))
    ));
    assert!(matches!(
        choose_manager_agent(Some("claude@0.4.1"), None, &two_defaults(), &everything),
        Err(NoManagerAgent::Invalid(
            NoSessionAgent::VersionPinned { .. }
        ))
    ));
}

/// `manager.agent` naming an agent that is not installed is reported as its
/// own case, not resolved: what follows is the operator's open question (c).
/// In particular it does not fall back to `default-agents`.
///
/// @tag inbox-prioritization
/// @spec specs/Configuration.md#manager-section
#[test]
fn test_manager_agent_not_installed_is_reported_not_resolved() {
    assert_eq!(
        choose_manager_agent(Some("codex"), None, &two_defaults(), &only_claude),
        Err(NoManagerAgent::NotInstalled {
            agent: AgentSoftware::Codex
        })
    );
}

/// Neither key set and no installed `default-agents` entry: there is no
/// Manager, and the reason says why in terms of `default-agents`.
///
/// @tag inbox-prioritization
/// @spec specs/Configuration.md#manager-section
#[test]
fn test_no_manager_without_a_key_or_an_installed_default_agent() {
    let error =
        choose_manager_agent(None, None, &json!({}), &everything).expect_err("nothing configured");
    assert!(matches!(
        error,
        NoManagerAgent::NoDefaultAgent(NoSessionAgent::NotConfigured { .. })
    ));
    let message = error.to_string();
    assert!(message.contains("manager.agent"), "{message}");
    assert!(message.contains("default-agents"), "{message}");
    assert!(
        !message.contains("ah session new"),
        "the Manager's reason names its own keys: {message}"
    );

    let error = choose_manager_agent(None, Some("opus"), &two_defaults(), &nothing)
        .expect_err("none installed");
    assert!(matches!(
        error,
        NoManagerAgent::NoDefaultAgent(NoSessionAgent::NoneAvailable { .. })
    ));
    let message = error.to_string();
    assert!(message.contains("codex, claude"), "{message}");

    // A default-agents entry that is not an agent is the configuration's
    // fault, reported as such.
    let broken = json!({"default-agents": [{"software": "notanagent"}]});
    assert!(matches!(
        choose_manager_agent(None, None, &broken, &everything),
        Err(NoManagerAgent::NoDefaultAgent(
            NoSessionAgent::Unknown { .. }
        ))
    ));
}

/// The model is the chosen entry's own, read the way the entry was chosen:
/// an entry spelled `claude@latest` or with spaces keeps its model, and an
/// entry without one is not filled in from a later entry for the same agent
/// (review finding, 2026-11-11). `ah session new` reads it the same way.
///
/// @tag inbox-prioritization
/// @spec specs/Configuration.md#manager-section
#[test]
fn test_the_model_is_the_chosen_entrys_own() {
    let latest = json!({"default-agents": [{"software": " claude@latest ", "model": "opus"}]});
    assert_eq!(
        choose_manager_agent(None, None, &latest, &everything),
        Ok(choice(AgentSoftware::Claude, Some("opus")))
    );
    assert_eq!(
        configured_session_model(AgentSoftware::Claude, &latest),
        Some("opus".to_string())
    );
    let twice = json!({"default-agents": [
        {"software": "claude"},
        {"software": "claude", "model": "sonnet"},
    ]});
    assert_eq!(
        choose_manager_agent(None, None, &twice, &everything),
        Ok(choice(AgentSoftware::Claude, None))
    );
    assert_eq!(
        configured_session_model(AgentSoftware::Claude, &twice),
        None
    );
}

/// An agent counts as installed exactly when the launcher's own binary resolution finds it
/// (`agent_cli_is_installed` is "`crate::agent_binary::AgentBinary::from_agent_type` and
/// nothing else ... including the `AH_CLAUDE_BINARY`-style overrides"): an `AH_CODEX_BINARY`
/// naming an executable makes `codex` installed, and a cloud agent, which has no CLI for the
/// launcher to resolve, never is.
#[test]
#[serial_test::serial(env)]
fn an_agent_is_installed_exactly_when_the_launcher_resolves_its_binary() {
    let _env = crate::test_env::EnvRestore::capture(&["AH_CODEX_BINARY"]);
    let dir = tempfile::tempdir().expect("create a directory for the stand-in");
    let stand_in = dir.path().join("codex");
    std::fs::write(&stand_in, "#!/bin/sh\nexit 0\n").expect("write the stand-in");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755))
            .expect("make the stand-in executable");
    }
    std::env::set_var("AH_CODEX_BINARY", &stand_in);
    // The launcher resolves `codex` to the stand-in, whatever this host has on `PATH`.
    assert_eq!(
        crate::agent_binary::AgentBinary::from_agent_type(&AgentSoftware::Codex)
            .map(|binary| binary.path),
        Some(stand_in)
    );
    assert!(agent_cli_is_installed(AgentSoftware::Codex));
    for agent in [AgentSoftware::CloudCodex, AgentSoftware::CloudJules] {
        assert!(
            !agent_cli_is_installed(agent),
            "{agent:?} has no CLI to resolve"
        );
    }
}
