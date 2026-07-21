// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X7d verification: installing a Plugin-Framework extra whose `ah-extra.json`
//! declares bundled `parts.agentSkills` genuinely lands those skill files into
//! the `ah-agents` per-agent skill directories at install time; an extra with no
//! `agentSkills` lands nothing; the flag being off lands nothing; and a disable /
//! removal reconciliation removes exactly what was landed.
//!
//! Every assertion is against real files in an isolated temp root — never a mock.

use std::path::Path;

use ah_agents::{install_extra_agent_skills, skill_capable_agents, uninstall_extra_agent_skills};
use ah_domain_types::AgentSoftware;
use ah_plugin_protocol::marketplace::ExtraBundle;
use serde_json::json;

fn fixtures_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Parse an extra bundle's `ah-extra.json` from a fixture directory.
fn load_bundle(dir: &Path) -> ExtraBundle {
    let text = std::fs::read_to_string(dir.join("ah-extra.json")).expect("ah-extra.json readable");
    let value: serde_json::Value = serde_json::from_str(&text).expect("ah-extra.json parses");
    ExtraBundle::parse(&value).expect("ah-extra.json is a valid extra bundle")
}

#[test]
fn test_extra_install_lands_agent_skills() {
    let enabled = json!({ "experimental": { "plugins": true } });
    let agents = skill_capable_agents();

    // ---- Case 1: an extra WITH bundled agentSkills lands real files ---------
    let extra_dir = fixtures_dir().join("extra-agent-skills");
    let bundle = load_bundle(&extra_dir);
    assert_eq!(
        bundle.agent_skills,
        vec!["skills/repo-query".to_string()],
        "the fixture must declare its agentSkills part"
    );

    let root = tempfile::tempdir().unwrap();
    let root = root.path();

    let landed = install_extra_agent_skills(&enabled, &extra_dir, &bundle, agents, root).unwrap();

    // One skill × three skill-capable agents (Claude, Codex, Cursor).
    assert_eq!(
        landed.len(),
        3,
        "one bundled skill landed for each skill-capable agent"
    );

    let expected_content =
        std::fs::read_to_string(extra_dir.join("skills/repo-query/SKILL.md")).unwrap();

    // Each agent's SKILL.md exists at exactly the ah-agents skill location, with
    // the bundled payload content (front-matter `name:` → directory `repo-query`).
    for (agent, rel) in [
        (AgentSoftware::Claude, ".claude/skills/repo-query/SKILL.md"),
        (AgentSoftware::Codex, ".codex/skills/repo-query/SKILL.md"),
        (
            AgentSoftware::CursorCli,
            ".cursor/skills/repo-query/SKILL.md",
        ),
    ] {
        let path = root.join(rel);
        assert!(
            path.is_file(),
            "{agent:?} skill file must be landed at {rel}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            expected_content,
            "{agent:?} landed skill must carry the bundled payload byte-for-byte"
        );
        assert!(
            landed.iter().any(|l| l.path == path && l.agent == agent),
            "the landed record must name {agent:?} at {rel}"
        );
    }

    // Idempotency: a second install rewrites byte-identical files + same set.
    let landed2 = install_extra_agent_skills(&enabled, &extra_dir, &bundle, agents, root).unwrap();
    assert_eq!(landed, landed2, "install is idempotent");

    // ---- Case 2: disable / removal reconciliation removes exactly those ------
    let removed = uninstall_extra_agent_skills(&landed).unwrap();
    assert_eq!(
        removed.len(),
        3,
        "uninstall removes exactly the landed skill files"
    );
    for l in &landed {
        assert!(!l.path.exists(), "uninstall must remove {:?}", l.path);
        // The now-empty per-skill directory is pruned too.
        assert!(
            !l.path.parent().unwrap().exists(),
            "the empty per-skill dir must be pruned: {:?}",
            l.path.parent().unwrap()
        );
    }

    // ---- Case 3: an extra WITHOUT agentSkills is a strict no-op -------------
    let noop_dir = fixtures_dir().join("extra-plugins-only");
    let noop_bundle = load_bundle(&noop_dir);
    assert!(
        noop_bundle.agent_skills.is_empty(),
        "the no-op fixture declares no agentSkills"
    );

    let noop_root = tempfile::tempdir().unwrap();
    let noop_root = noop_root.path();
    let noop_landed =
        install_extra_agent_skills(&enabled, &noop_dir, &noop_bundle, agents, noop_root).unwrap();
    assert!(
        noop_landed.is_empty(),
        "a bundle without agentSkills lands nothing"
    );
    // Not a single skill directory was created.
    for rel in [".claude", ".codex", ".cursor"] {
        assert!(
            !noop_root.join(rel).exists(),
            "no agent skill tree may be created for a skill-less extra ({rel})"
        );
    }

    // ---- Case 4: flag OFF → lands nothing even with agentSkills declared ----
    let disabled = json!({ "experimental": { "plugins": false } });
    let gated_root = tempfile::tempdir().unwrap();
    let gated_root = gated_root.path();
    let gated_landed =
        install_extra_agent_skills(&disabled, &extra_dir, &bundle, agents, gated_root).unwrap();
    assert!(
        gated_landed.is_empty(),
        "with experimental.plugins off the landing path is inert"
    );
    assert!(
        !gated_root.join(".claude").exists(),
        "flag-off install must not touch the agent skill tree"
    );
}
