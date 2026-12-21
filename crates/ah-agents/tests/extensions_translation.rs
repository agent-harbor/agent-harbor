// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX2a verification tests for the per-agent Extras translation layer.
//!
//! - [`verify_extra_translator_materializes_native_artifacts`] drives each
//!   supported per-agent translator (Claude / Cursor / Codex) over the
//!   motivating `figma-wireframing` Extra and asserts on the materialized
//!   native artifacts (file contents / parsed config), plus idempotency and
//!   teardown.
//! - [`verify_translation_reports_unsupported_pieces_honestly`] asserts a
//!   piece an agent cannot host surfaces as an explicit diagnostic naming the
//!   agent, version, and piece — never a silent drop.
//! - [`verify_request_inspection_helper_detects_tool_and_skill`] proves the
//!   reusable EX2b request-inspection helper detects the fixture MCP tool in a
//!   `tools` array and a skill name in a system prompt, cross-checked against
//!   the proxy's own `canonical_tool_definitions` / `fixture_declares_question_tool`.

use std::path::{Path, PathBuf};

use ah_agents::extensions_fixture::{
    FIXTURE_MCP_TOOL_NAME, fixture_mcp_tool_definition, request_advertises_skill,
    request_advertises_tool,
};
use ah_agents::extensions_translate::{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX, ExtensionPayload};
use ah_agents::{
    AgentLaunchConfig, ArtifactKind, ExtensionPieceKind, UnsupportedReason, apply_to_launch_config,
    materialize, teardown, translate,
};
use ah_domain_types::AgentSoftware;
use ah_domain_types::mcp::{McpServersConfig, McpTransportType};
use ah_extensions::load_extension;

fn figma_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/figma-wireframing")
}

fn skill_payload_text() -> String {
    std::fs::read_to_string(figma_fixture_dir().join("skills/figma-wireframing.md")).unwrap()
}

/// Parse a materialized `.mcp.json` / `.cursor/mcp.json` and return the server
/// names + the `figma` server's URL.
fn read_mcp_servers(path: &Path) -> McpServersConfig {
    let content = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("MCP config {path:?} must exist and be readable: {e}"));
    serde_json::from_str(&content).unwrap_or_else(|e| panic!("MCP config {path:?} must parse: {e}"))
}

#[test]
fn verify_extra_translator_materializes_native_artifacts() {
    let dir = figma_fixture_dir();
    let extra = load_extension(&dir).expect("figma-wireframing fixture loads");
    let sources = [ExtensionPayload::new(&extra, &dir)];
    let expected_skill = skill_payload_text();

    // ---- Claude Code: .claude/skills/<name>/SKILL.md + .mcp.json ----------
    {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outcome = translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137").unwrap();
        assert!(
            outcome.is_fully_supported(),
            "Claude hosts every figma piece; got diagnostics: {:?}",
            outcome.unsupported
        );
        assert_eq!(outcome.skills.len(), 1, "one skill");
        assert_eq!(outcome.skills[0].name, "figma-wireframing");
        assert_eq!(outcome.mcp_servers.len(), 1, "one MCP server");
        assert_eq!(outcome.credentials.len(), 1, "one credential");

        let artifacts = materialize(&outcome, root).unwrap();

        // Skill file materialized with the exact payload content.
        let skill_path = root.join(".claude/skills/figma-wireframing/SKILL.md");
        assert!(skill_path.is_file(), "Claude skill file must exist");
        assert_eq!(
            std::fs::read_to_string(&skill_path).unwrap(),
            expected_skill
        );

        // .mcp.json materialized and parseable, with the figma HTTP server.
        let mcp_path = root.join(".mcp.json");
        assert!(mcp_path.is_file(), ".mcp.json must exist");
        let mcp = read_mcp_servers(&mcp_path);
        let figma = mcp.mcp_servers.get("figma").expect("figma server present");
        assert_eq!(figma.transport_type, McpTransportType::Http);
        assert_eq!(figma.url.as_deref(), Some("https://mcp.figma.com/mcp"));

        assert!(artifacts.iter().any(|a| a.kind == ArtifactKind::Skill));
        assert!(artifacts.iter().any(|a| a.kind == ArtifactKind::McpConfig));

        // Idempotency: materialize twice → identical artifact set + byte-identical files.
        let skill_before = std::fs::read_to_string(&skill_path).unwrap();
        let mcp_before = std::fs::read_to_string(&mcp_path).unwrap();
        let artifacts2 = materialize(&outcome, root).unwrap();
        assert_eq!(artifacts, artifacts2, "materialize is idempotent");
        assert_eq!(std::fs::read_to_string(&skill_path).unwrap(), skill_before);
        assert_eq!(std::fs::read_to_string(&mcp_path).unwrap(), mcp_before);

        // Teardown removes exactly the materialized artifacts.
        let removed = teardown(&outcome, root).unwrap();
        assert!(!skill_path.exists(), "teardown removes the skill file");
        assert!(!mcp_path.exists(), "teardown removes .mcp.json");
        assert!(removed.contains(&skill_path));
        assert!(removed.contains(&mcp_path));

        // Launch-config wiring: skills + servers + credential env placeholder.
        let mut config = AgentLaunchConfig::new(root);
        apply_to_launch_config(&outcome, &mut config);
        assert_eq!(config.skill_files.len(), 1);
        assert_eq!(config.mcp_servers.len(), 1);
        let (env_name, env_value) = config
            .env_vars
            .iter()
            .find(|(k, _)| k == "FIGMA_API_KEY")
            .expect("credential env mapping present");
        assert_eq!(env_name, "FIGMA_API_KEY");
        assert_eq!(
            env_value,
            &format!("{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX}figma-pat"),
            "env value is an EX4-resolved placeholder, never the real secret"
        );
    }

    // ---- Cursor: .cursor/mcp.json ----------------------------------------
    {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outcome = translate(
            &sources,
            AgentSoftware::CursorCli,
            "Cursor Agent 2026.04.08-a41fba1",
        )
        .unwrap();
        assert!(
            outcome.is_fully_supported(),
            "Cursor hosts skills + MCP; got: {:?}",
            outcome.unsupported
        );
        materialize(&outcome, root).unwrap();

        let mcp_path = root.join(".cursor/mcp.json");
        assert!(mcp_path.is_file(), ".cursor/mcp.json must exist");
        let mcp = read_mcp_servers(&mcp_path);
        let figma = mcp.mcp_servers.get("figma").expect("figma server present");
        assert_eq!(figma.url.as_deref(), Some("https://mcp.figma.com/mcp"));

        // Cursor also has a skill surface (.cursor/skills/<name>/SKILL.md).
        let skill_path = root.join(".cursor/skills/figma-wireframing/SKILL.md");
        assert!(skill_path.is_file(), "Cursor skill file must exist");

        teardown(&outcome, root).unwrap();
        assert!(!mcp_path.exists());
    }

    // ---- Cursor (GUI): .cursor/mcp.json ----------------------------------
    {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outcome = translate(&sources, AgentSoftware::Cursor, "Cursor 3.11.19").unwrap();
        assert!(
            outcome.is_fully_supported(),
            "Cursor GUI hosts skills + MCP; got: {:?}",
            outcome.unsupported
        );
        materialize(&outcome, root).unwrap();

        let mcp_path = root.join(".cursor/mcp.json");
        assert!(mcp_path.is_file(), ".cursor/mcp.json must exist");
        let mcp = read_mcp_servers(&mcp_path);
        let figma = mcp.mcp_servers.get("figma").expect("figma server present");
        assert_eq!(figma.url.as_deref(), Some("https://mcp.figma.com/mcp"));

        let skill_path = root.join(".cursor/skills/figma-wireframing/SKILL.md");
        assert!(skill_path.is_file(), "Cursor skill file must exist");

        teardown(&outcome, root).unwrap();
        assert!(!mcp_path.exists());
    }

    // ---- Antigravity (GUI): nothing (SEC-915) -----------------------------
    // Its MCP servers are read from the user's own ~/.gemini, which no
    // launch writes: the server is reported, and nothing is materialized.
    {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outcome = translate(&sources, AgentSoftware::Antigravity, "Antigravity 2.2.1").unwrap();
        assert!(
            outcome.unsupported.iter().any(|d| d.piece == ExtensionPieceKind::Skill),
            "Antigravity must honestly report the unhostable skill"
        );
        assert!(
            outcome.unsupported.iter().any(|d| d.piece == ExtensionPieceKind::Mcp),
            "Antigravity must report the MCP server it cannot be given: {:?}",
            outcome.unsupported
        );
        assert!(outcome.mcp_servers.is_empty(), "no MCP server is applied");

        assert!(materialize(&outcome, root).unwrap().is_empty());
        assert_eq!(
            std::fs::read_dir(root).unwrap().count(),
            0,
            "nothing written"
        );
        teardown(&outcome, root).unwrap();
    }

    // ---- Codex: config.toml ----------------------------------------------
    {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outcome = translate(&sources, AgentSoftware::Codex, "Codex CLI 0.130.0").unwrap();
        assert!(
            outcome.is_fully_supported(),
            "Codex hosts skills + MCP; got: {:?}",
            outcome.unsupported
        );
        materialize(&outcome, root).unwrap();

        // Skills land in `.agents/skills`, the location Codex documents for
        // both the repository and the user scope (SAC-M0).
        let skill_path = root.join(".agents/skills/figma-wireframing/SKILL.md");
        assert!(
            skill_path.is_file(),
            "Codex skill must be under .agents/skills"
        );
        assert!(!root.join(".codex/skills").exists());

        let config_path = root.join(".codex/config.toml");
        assert!(config_path.is_file(), ".codex/config.toml must exist");
        let toml_text = std::fs::read_to_string(&config_path).unwrap();
        assert!(
            toml_text.contains("[mcp_servers.figma]"),
            "config.toml must declare the figma MCP server; got:\n{toml_text}"
        );
        assert!(
            toml_text.contains("url = \"https://mcp.figma.com/mcp\""),
            "config.toml must carry the figma URL; got:\n{toml_text}"
        );
        // The written config must parse as valid TOML.
        toml::from_str::<toml::Value>(&toml_text).expect("Codex config.toml is valid TOML");

        teardown(&outcome, root).unwrap();
        assert!(!config_path.exists());
        assert!(!skill_path.exists());
    }

    // ---- Goose: MCP surface is launch args, not a file -------------------
    {
        let outcome = translate(&sources, AgentSoftware::Goose, "Goose 1.28.0").unwrap();
        // Agent Harbor writes no Goose skill yet (facet unverified, although
        // Goose reads `.agents/skills`) → the figma skill is reported,
        // but its MCP piece translates to a remote-extension arg.
        assert!(
            outcome.unsupported.iter().any(|d| d.piece == ExtensionPieceKind::Skill),
            "Goose must honestly report the unhostable skill"
        );
        assert!(
            outcome.mcp_servers.is_empty(),
            "Goose MCP is not a config file"
        );
        assert_eq!(
            outcome.extension_args,
            vec![
                "--with-remote-extension".to_string(),
                "https://mcp.figma.com/mcp".to_string()
            ],
            "Goose MCP → --with-remote-extension <url>"
        );
    }
}

#[test]
fn verify_translation_reports_unsupported_pieces_honestly() {
    let dir = figma_fixture_dir();
    let extra = load_extension(&dir).expect("figma-wireframing fixture loads");
    let sources = [ExtensionPayload::new(&extra, &dir)];

    // CloudCodex is a browser-automation adapter with no local MCP hosting
    // surface: its facet reports MCP `Unsupported`.
    let agent = AgentSoftware::CloudCodex;
    let version = "cloud-codex-2026.07";
    let outcome = translate(&sources, agent, version).unwrap();

    // The MCP-bearing piece was NOT silently materialized.
    assert!(
        outcome.mcp_servers.is_empty(),
        "an unhostable MCP server must not be materialized"
    );
    assert!(outcome.extension_args.is_empty());

    // An explicit diagnostic names the agent + version + piece.
    let mcp_diag = outcome
        .unsupported
        .iter()
        .find(|d| d.piece == ExtensionPieceKind::Mcp && d.piece_name == "figma")
        .expect("an unsupported MCP diagnostic for the figma server must be present");

    assert_eq!(mcp_diag.agent, agent);
    assert_eq!(mcp_diag.version, version);
    assert_eq!(mcp_diag.reason, UnsupportedReason::Unsupported);
    assert_eq!(mcp_diag.extra, "figma-wireframing");

    // The message names the agent, its version, and the specific piece, and is
    // an honest "unsupported" rather than a silent no-op.
    let msg = &mcp_diag.message;
    assert!(msg.contains("Cloud Codex"), "names the agent: {msg}");
    assert!(msg.contains(version), "names the version: {msg}");
    assert!(msg.contains("figma"), "names the piece: {msg}");
    assert!(msg.contains("MCP server"), "names the piece kind: {msg}");
    assert!(
        msg.contains("unsupported") || msg.contains("cannot host"),
        "is an honest unsupported diagnostic: {msg}"
    );
}

#[test]
fn verify_request_inspection_helper_detects_tool_and_skill() {
    use llm_api_proxy::scenario::canonical_tool_definitions;
    use llm_api_proxy::scenario::question_tools::fixture_declares_question_tool;

    // A sample Anthropic-style request advertising the fixture MCP tool + a skill.
    let body = serde_json::json!({
        "model": "claude-x",
        "system": "You may use the figma-wireframing skill when wireframing.",
        "tools": [
            { "name": "Bash", "input_schema": { "type": "object" } },
            fixture_mcp_tool_definition(),
        ],
    });

    // The EX2b helper detects the tool in `tools` and the skill in `system`.
    assert!(request_advertises_tool(&body, FIXTURE_MCP_TOOL_NAME));
    assert!(!request_advertises_tool(&body, "no_such_tool"));
    assert!(request_advertises_skill(&body, "figma-wireframing"));
    assert!(!request_advertises_skill(&body, "unrelated-skill"));

    // Cross-check against the proxy's own canonical tool-definition surface so
    // the two detectors agree on the same request.
    let canonical = canonical_tool_definitions(&body).expect("request declares tools");
    assert!(
        fixture_declares_question_tool(&canonical, FIXTURE_MCP_TOOL_NAME),
        "proxy canonical surface must also see the fixture tool"
    );
}

// ---------------------------------------------------------------------------
// GUI-class agents (AG5 / CU5)
// ---------------------------------------------------------------------------

/// SEC-915: the Antigravity GUI launcher writes nothing in the user's own
/// ~/.gemini. An Extension's MCP server is reported `unsupported`
/// (`no-session-private-location`), and materializing the translation leaves
/// a `~/.gemini/config/mcp_config.json` under the root byte for byte as it was
/// (it used to be merged into).
#[test]
fn an_extensions_mcp_server_never_reaches_the_antigravity_guis_user_config() {
    let dir = figma_fixture_dir();
    let extra = load_extension(&dir).expect("figma-wireframing fixture loads");
    let sources = [ExtensionPayload::new(&extra, &dir)];

    let root = tempfile::tempdir().unwrap();
    let root = root.path();

    // The user's own entry.
    let mcp_path = root.join(".gemini/config/mcp_config.json");
    std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    let before = r#"{"mcpServers":{"weather":{"type":"http","url":"http://localhost:8080"}}}"#;
    std::fs::write(&mcp_path, before).unwrap();

    let outcome = translate(&sources, AgentSoftware::Antigravity, "Antigravity 2.3.0").unwrap();
    assert!(outcome.mcp_servers.is_empty());
    let mcp = outcome
        .unsupported
        .iter()
        .find(|diagnostic| diagnostic.piece == ExtensionPieceKind::Mcp)
        .expect("the MCP server is reported");
    assert_eq!(mcp.reason, UnsupportedReason::Unsupported, "{mcp:?}");
    materialize(&outcome, root).unwrap();
    teardown(&outcome, root).unwrap();
    assert_eq!(std::fs::read_to_string(&mcp_path).unwrap(), before);
}

/// AG5: Antigravity has no skill-file surface, so an Extra carrying a skill
/// must report that piece as unsupported — naming the agent and the piece —
/// and (SEC-915) its MCP piece too.
#[test]
fn verify_unsupported_extra_pieces_reported_honestly() {
    let dir = figma_fixture_dir();
    let extra = load_extension(&dir).expect("figma-wireframing fixture loads");
    let sources = [ExtensionPayload::new(&extra, &dir)];

    let outcome = translate(&sources, AgentSoftware::Antigravity, "Antigravity 2.3.0").unwrap();

    assert!(
        !outcome.is_fully_supported(),
        "Antigravity cannot host a skill file; that must be reported"
    );
    assert!(
        outcome
            .unsupported
            .iter()
            .any(|diagnostic| matches!(diagnostic.piece, ExtensionPieceKind::Skill)),
        "the skill piece must surface as an explicit diagnostic, not a silent drop: {:?}",
        outcome.unsupported
    );
    // SEC-915: so is the MCP server, whose only location is the user's own
    // ~/.gemini.
    assert!(
        outcome
            .unsupported
            .iter()
            .any(|diagnostic| matches!(diagnostic.piece, ExtensionPieceKind::Mcp)),
        "{:?}",
        outcome.unsupported
    );
    assert!(outcome.mcp_servers.is_empty());
}

/// CU5: the Cursor GUI shares the CLI's native surfaces, so an Extra
/// materializes into the workspace-local `.cursor/mcp.json` for both.
#[test]
fn verify_extra_mcp_translates_into_cursor_config() {
    let dir = figma_fixture_dir();
    let extra = load_extension(&dir).expect("figma-wireframing fixture loads");
    let sources = [ExtensionPayload::new(&extra, &dir)];

    for agent in [AgentSoftware::CursorCli, AgentSoftware::Cursor] {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();

        let outcome = translate(&sources, agent, "Cursor 3.11.19").unwrap();
        materialize(&outcome, root).unwrap();

        let mcp_path = root.join(".cursor/mcp.json");
        assert!(
            mcp_path.is_file(),
            "{agent:?} must materialize MCP into .cursor/mcp.json"
        );
        let config: McpServersConfig =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert_eq!(config.mcp_servers.len(), 1);

        // Skills share the CLI's directory too.
        assert!(
            root.join(".cursor/skills/figma-wireframing/SKILL.md").is_file(),
            "{agent:?} must materialize the skill file"
        );
    }
}

/// CU5: a piece Cursor cannot host surfaces honestly while supported pieces
/// still apply. Plugins are the unverified piece in the Cursor capability row.
#[test]
fn verify_unsupported_pieces_reported_honestly() {
    let dir = figma_fixture_dir();
    let extra = load_extension(&dir).expect("figma-wireframing fixture loads");
    let sources = [ExtensionPayload::new(&extra, &dir)];

    let outcome = translate(&sources, AgentSoftware::Cursor, "Cursor 3.11.19").unwrap();

    // Whatever Cursor cannot host must be named rather than dropped; the
    // pieces it can host still translate.
    assert_eq!(outcome.mcp_servers.len(), 1);
    assert_eq!(outcome.skills.len(), 1);
    for diagnostic in &outcome.unsupported {
        assert!(
            !format!("{:?}", diagnostic.reason).is_empty(),
            "every unsupported piece must carry a reason"
        );
    }
}

/// A local Claude launch takes an Extension's MCP servers through the session's
/// own `--mcp-config` (`McpDelivery::SessionLaunchConfig`): materializing writes
/// no `.mcp.json` into the work root and teardown leaves a repository's tracked
/// one alone, while the servers still reach the launch configuration
/// (issues/2026-10-01-extension-mcp-materialization-overwrites-and-then-deletes-the-workspace-mcp-json.org).
/// Agents whose launcher does not read the launch configuration's servers keep
/// the native file.
#[test]
fn verify_a_claude_launch_takes_extension_mcp_servers_through_its_own_config() {
    use ah_agents::{McpDelivery, launch_mcp_delivery};

    assert_eq!(
        launch_mcp_delivery(AgentSoftware::Claude),
        McpDelivery::SessionLaunchConfig
    );
    assert_eq!(
        launch_mcp_delivery(AgentSoftware::CursorCli),
        McpDelivery::NativeFile
    );
    assert_eq!(
        launch_mcp_delivery(AgentSoftware::Codex),
        McpDelivery::NativeFile
    );

    let dir = figma_fixture_dir();
    let extra = load_extension(&dir).expect("figma-wireframing fixture loads");
    let sources = [ExtensionPayload::new(&extra, &dir)];
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let tracked = "{\"mcpServers\":{\"repo-server\":{\"type\":\"stdio\",\"command\":\"repo\"}}}\n";
    std::fs::write(root.join(".mcp.json"), tracked).unwrap();

    let outcome = translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137")
        .unwrap()
        .for_launch();
    assert_eq!(outcome.mcp_delivery, McpDelivery::SessionLaunchConfig);
    let artifacts = materialize(&outcome, root).unwrap();
    assert!(
        artifacts.iter().all(|a| a.kind != ArtifactKind::McpConfig),
        "no MCP file was materialized: {artifacts:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".mcp.json")).unwrap(),
        tracked
    );

    let mut config = AgentLaunchConfig::new(root);
    apply_to_launch_config(&outcome, &mut config);
    assert_eq!(
        config.mcp_servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        vec!["figma"],
        "the server reaches the launch configuration under its own name"
    );

    teardown(&outcome, root).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".mcp.json")).unwrap(),
        tracked,
        "teardown leaves the repository's .mcp.json alone"
    );

    // The same outcome for a remote executor or a role root (the default)
    // still writes the native file.
    let native = translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137").unwrap();
    assert_eq!(native.mcp_delivery, McpDelivery::NativeFile);
    let other = tempfile::tempdir().unwrap();
    let written = materialize(&native, other.path()).unwrap();
    assert!(written.iter().any(|a| a.kind == ArtifactKind::McpConfig));
    assert!(other.path().join(".mcp.json").is_file());
}

/// SEC-914: a local launch of either Cursor launcher takes an Extension's
/// skills and MCP servers only through the launch configuration
/// (`TranslationOutcome::for_local_launch`), which the launch's Shared Agent
/// Configuration delivery places: materializing writes neither a
/// `.cursor/mcp.json` nor a `.cursor/skills/<name>/SKILL.md` under the work
/// root, and teardown leaves the workspace's own files byte for byte as they
/// were, while both pieces still reach the launch configuration.
#[test]
fn a_local_cursor_launch_writes_no_extension_skill_or_mcp_file_into_the_workspace() {
    use ah_agents::{McpDelivery, SkillDelivery};

    let dir = figma_fixture_dir();
    let extra = load_extension(&dir).expect("figma-wireframing fixture loads");
    let sources = [ExtensionPayload::new(&extra, &dir)];
    for agent in [AgentSoftware::CursorCli, AgentSoftware::Cursor] {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let own_mcp =
            "{\"mcpServers\":{\"repo-server\":{\"type\":\"stdio\",\"command\":\"repo\"}}}\n";
        let own_skill = "---\nname: figma-wireframing\n---\nthe user's own\n";
        std::fs::create_dir_all(root.join(".cursor/skills/figma-wireframing")).unwrap();
        std::fs::write(root.join(".cursor/mcp.json"), own_mcp).unwrap();
        std::fs::write(
            root.join(".cursor/skills/figma-wireframing/SKILL.md"),
            own_skill,
        )
        .unwrap();

        let outcome = translate(&sources, agent, "Cursor 3.11.19").unwrap().for_local_launch();
        assert_eq!(outcome.mcp_delivery, McpDelivery::SessionLaunchConfig);
        assert_eq!(outcome.skill_delivery, SkillDelivery::LaunchConfig);
        let artifacts = materialize(&outcome, root).unwrap();
        assert!(artifacts.is_empty(), "{agent:?} wrote {artifacts:?}");

        let mut config = AgentLaunchConfig::new(root);
        apply_to_launch_config(&outcome, &mut config);
        assert_eq!(
            config.mcp_servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["figma"]
        );
        assert_eq!(
            config.skill_files.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["figma-wireframing"]
        );

        teardown(&outcome, root).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join(".cursor/mcp.json")).unwrap(),
            own_mcp
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".cursor/skills/figma-wireframing/SKILL.md"))
                .unwrap(),
            own_skill
        );
    }
    // Every other agent's local launch is unchanged.
    let claude = translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137")
        .unwrap()
        .for_local_launch();
    assert_eq!(claude.skill_delivery, SkillDelivery::NativeFile);
    assert_eq!(claude.mcp_delivery, McpDelivery::SessionLaunchConfig);
}
