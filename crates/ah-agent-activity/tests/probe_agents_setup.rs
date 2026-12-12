// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the version probe writes into an agent's scratch home so that the
//! agent's own turn-end signal reaches a marker file (Live-Upgrades.md
//! § Versions no declaration covers: "the `turn_end_report` fires at a turn's
//! end"). The hooks are the ones Agent Harbor installs (`ah-agents`), pointed at
//! a script that records each call, so the probe checks the configuration the
//! product ships and not a copy of it.
//!
//! No mocks: the files are written to a real directory and read back. What an
//! agent does with them is measured in the lab (`probe_lab_agents.rs`,
//! `specs/evidence/live-upgrades-lu-m5/turn-end-hooks.md`).

#![cfg(unix)]

use std::path::Path;

use ah_agent_activity::{PreparedLab, declaration_for, prepare_agent_lab};
use ah_test_process_tree::retry_while_text_file_busy;

fn prepare(agent: &str, root: &Path) -> PreparedLab {
    let declaration = declaration_for(agent).unwrap();
    prepare_agent_lab(declaration, Path::new("/bin/true"), root, 18999).expect("the lab is set up")
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("{}: {error}", path.as_ref().display()))
}

/// The marker is a file of the lab's own, and the script that writes it is
/// executable and records every argument it is given.
fn assert_hook_script(lab: &PreparedLab, root: &Path) {
    let marker = lab.session.turn_end.as_ref().expect("a turn-end marker");
    assert!(
        marker.path.starts_with(root),
        "the marker is inside the lab"
    );
    let script = root.join("turn-end-hook.sh");
    use std::os::unix::fs::PermissionsExt;
    assert_ne!(
        std::fs::metadata(&script).unwrap().permissions().mode() & 0o100,
        0
    );
    // The lab wrote the script with `std::fs::write` a moment ago, and the
    // other tests here spawn processes meanwhile: one spawned while the
    // script was open for writing holds the descriptor until it executes its
    // own program, and running the script in that window fails with ETXTBSY.
    let output = retry_while_text_file_busy(|| {
        std::process::Command::new(&script)
            .args(["agent", "turn-boundary", "ended"])
            .status()
    })
    .unwrap();
    assert!(output.success());
    assert!(read(&marker.path).contains("agent turn-boundary ended"));
}

#[test]
fn claude_gets_its_stop_hook_in_the_config_dir() {
    let root = tempfile::tempdir().unwrap();
    let lab = prepare("claude-code", root.path());
    let settings: serde_json::Value =
        serde_json::from_str(&read(root.path().join("claude/settings.json"))).unwrap();
    let command = settings["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
    assert!(command.contains("turn-end-hook.sh"), "{command}");
    assert!(command.contains("awaiting-input"), "{command}");
    assert_hook_script(&lab, root.path());
    assert_eq!(
        lab.session.turn_end.as_ref().unwrap().expect,
        "awaiting-input"
    );
}

#[test]
fn codex_gets_its_notify_program_in_config_toml() {
    let root = tempfile::tempdir().unwrap();
    let lab = prepare("codex", root.path());
    let config = read(root.path().join("codex/config.toml"));
    let parsed: toml::Table = config.parse().unwrap();
    let notify = parsed["notify"].as_array().unwrap();
    assert!(notify[0].as_str().unwrap().ends_with("turn-end-hook.sh"));
    assert_hook_script(&lab, root.path());
    // codex also notifies for its own title request; only the reply's turn counts.
    assert_eq!(
        lab.session.turn_end.as_ref().unwrap().expect,
        r#""last-assistant-message":"Lab reply.""#
    );
}

/// grok reads its config and hooks from `~/.grok`, and asks about trusting the
/// workspace once hooks exist, so the lab trusts its own workspace in advance.
#[test]
fn grok_gets_its_hook_file_a_home_based_config_and_a_trusted_workspace() {
    let root = tempfile::tempdir().unwrap();
    let lab = prepare("grok", root.path());
    let grok = root.path().join("home/.grok");
    let hooks: serde_json::Value =
        serde_json::from_str(&read(grok.join("hooks/agent-harbor-turns.json"))).unwrap();
    let command = hooks["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
    assert!(command.contains("turn-end-hook.sh") && command.ends_with("turn-boundary ended"));
    assert!(read(grok.join("config.toml")).contains("[endpoints]"));
    let trusted = read(grok.join("trusted_folders.toml"));
    let work = lab.session.cwd.display().to_string();
    assert!(
        trusted.contains(&work) && trusted.contains("trusted = true"),
        "{trusted}"
    );
    assert!(
        !lab.session.env.iter().any(|(name, _)| name == "GROK_HOME"),
        "GROK_HOME would move the hooks directory"
    );
    assert_hook_script(&lab, root.path());
    assert_eq!(
        lab.session.turn_end.as_ref().unwrap().expect,
        "turn-boundary ended"
    );
}

#[test]
fn opencode_gets_its_plugin_where_its_config_home_points() {
    let root = tempfile::tempdir().unwrap();
    let lab = prepare("opencode", root.path());
    let plugin = read(root.path().join("home/.config/opencode/plugin/agent-harbor-turns.js"));
    assert!(plugin.contains("turn-end-hook.sh") && plugin.contains("session.status"));
    let config_home = lab.session.env.iter().find(|(name, _)| name == "XDG_CONFIG_HOME").unwrap();
    assert_eq!(Path::new(&config_home.1), root.path().join("home/.config"));
    assert_hook_script(&lab, root.path());
}

/// agy loads a `hooks.json` but ran none of its hooks against the scenario mock
/// (measured 2026-11-09), so no check is made rather than a failing one.
#[test]
fn agy_has_no_turn_end_check() {
    let root = tempfile::tempdir().unwrap();
    let lab = prepare("agy", root.path());
    assert!(lab.session.turn_end.is_none());
}
