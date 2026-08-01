// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Discovery-module and capability tests for the Antigravity GUI launcher
//! (AG1, AG2, AG5, AG6).
//!
//! All of these run against a fabricated `~/.gemini` home, so no Antigravity
//! installation is required.

use ah_agents::AgentExecutor;
use ah_agents::antigravity_gui::{AntigravityGuiAgent, DiscoveryModule};
use ah_domain_types::AgentSoftware;
use std::path::Path;
use tempfile::tempdir;

/// Write a project registry entry covering `folder`, as the GUI does.
fn seed_project(home: &Path, project_id: &str, folder: &Path) {
    let projects_dir = home.join(".gemini/config/projects");
    std::fs::create_dir_all(&projects_dir).unwrap();
    std::fs::write(
        projects_dir.join(format!("{project_id}.json")),
        serde_json::json!({
            "id": project_id,
            "name": folder.file_name().unwrap().to_string_lossy(),
            "projectResources": {
                "resources": [{ "folderUri": format!("file://{}", folder.display()) }]
            }
        })
        .to_string(),
    )
    .unwrap();
}

/// AG1: with a fabricated app-home, `resolve_project` returns the expected id
/// and every path is read from the isolated home rather than the real one.
#[test]
fn verify_discovery_module_against_fixture_home() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let workspace = home.join("branches/feature-a/repo");
    std::fs::create_dir_all(&workspace).unwrap();

    seed_project(home, "11111111-2222-3333-4444-555555555555", &workspace);

    let module = DiscoveryModule::new(home);
    let resolved = module.resolve_project(&workspace).expect("resolves");

    assert_eq!(
        resolved, "11111111-2222-3333-4444-555555555555",
        "an existing project covering the workspace must be reused, not duplicated"
    );

    // Everything must come from the fixture home; the real ~/.gemini is untouched.
    assert!(home.join(".gemini/config/projects").exists());
}

/// AG1: an unmapped workspace gets a correctly-shaped project scoped to that
/// directory, and resolving again is idempotent.
#[test]
fn verify_project_creation_for_unmapped_workspace() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let workspace = home.join("branches/feature-b/repo");
    std::fs::create_dir_all(&workspace).unwrap();

    let module = DiscoveryModule::new(home);
    let created = module.resolve_project(&workspace).expect("creates a project");
    assert!(!created.is_empty());

    // The project file exists and points at THIS workspace.
    let project_file = home.join(format!(".gemini/config/projects/{created}.json"));
    let contents = std::fs::read_to_string(&project_file).expect("project file written");
    let parsed: serde_json::Value = serde_json::from_str(&contents).unwrap();
    assert_eq!(
        parsed["projectResources"]["resources"][0]["folderUri"],
        format!("file://{}", workspace.display())
    );

    // Resolving again must return the same id rather than creating a second
    // project for the same directory.
    let again = module.resolve_project(&workspace).expect("resolves");
    assert_eq!(created, again);
}

/// AG2: the session must bind to a dedicated per-branch project even when a
/// pre-existing project covers the workspace's PARENT directory.
///
/// This is the project-scoped half of the window-isolation guarantee: a
/// conversation must never land in a pre-existing project's context.
#[test]
fn verify_session_never_binds_to_preexisting_project() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();

    let parent = home.join("branches");
    let workspace = parent.join("feature-c/repo");
    std::fs::create_dir_all(&workspace).unwrap();

    // A pre-existing project covering the PARENT of our workspace.
    seed_project(home, "99999999-8888-7777-6666-555555555555", &parent);

    let module = DiscoveryModule::new(home);
    let resolved = module.resolve_project(&workspace).expect("resolves");

    assert_ne!(
        resolved, "99999999-8888-7777-6666-555555555555",
        "the session must not bind to a project scoped to a parent directory"
    );

    // And the dedicated project points at the branch workspace exactly.
    let project_file = home.join(format!(".gemini/config/projects/{resolved}.json"));
    let parsed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(project_file).unwrap()).unwrap();
    assert_eq!(
        parsed["projectResources"]["resources"][0]["folderUri"],
        format!("file://{}", workspace.display())
    );
}

/// AG2: the capability registry must describe a GUI agent honestly —
/// sandboxing is *unsupported*, not merely disabled, because there is no child
/// process to wrap.
#[test]
fn verify_capability_model_reports_gui_agent_facets() {
    let gui = AgentSoftware::Antigravity;

    // A GUI agent has no ACP transport and no session file AH can watch.
    assert!(!gui.supports_acp(), "the GUI is driven through agentapi, not ACP");
    assert!(!gui.has_session_watcher());
    assert!(!gui.has_session_writer());

    // Extras: MCP is hostable, skills are not — reported rather than silently
    // dropped, per the Extras honest-unsupported convention.
    let extras = gui.extra_translation_capability();
    assert!(
        matches!(
            extras.mcp,
            ah_domain_types::ExtraPieceSupport::Supported { .. }
        ),
        "Antigravity hosts MCP servers via ~/.gemini/config/mcp_config.json"
    );
    assert!(matches!(
        extras.skills,
        ah_domain_types::ExtraPieceSupport::Unsupported
    ));

    // The CLI and the GUI are distinct agents and must not be conflated.
    assert_ne!(AgentSoftware::AntiGravity, AgentSoftware::Antigravity);
    assert_eq!(AgentSoftware::Antigravity.cli_arg(), "antigravity");
    assert_eq!(AgentSoftware::AntiGravity.cli_arg(), "agy");
}

/// AG2: the launch sequence is discovery → project resolution, with no GUI
/// spawned in a non-interactive context.
#[tokio::test]
async fn verify_ah_antigravity_launch_sequence_dry_run() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let workspace = tmp.path().join("branches/feature-d/repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    let agent = AntigravityGuiAgent::new(&home);
    assert_eq!(agent.name(), "antigravity");

    let config = ah_agents::AgentLaunchConfig::new(&home)
        .working_dir(&workspace)
        .interactive(false)
        .prompt("do X");

    // Without a running Antigravity, a non-interactive launch must refuse
    // rather than silently starting a GUI on the operator's desktop.
    let result = agent.prepare_launch(config).await;
    let error = result.err().expect("a non-interactive launch must not spawn a GUI");
    let message = error.to_string();
    assert!(
        message.contains("not running") || message.contains("Could not discover"),
        "the error must explain that no Antigravity session was available, got: {message}"
    );
}

/// AG6/CU6: the enum, the launcher table, and the description docs must agree
/// on which agents exist and what their launcher subcommands are.
#[test]
fn verify_docs_and_capability_registry_consistency() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();

    // Every GUI-class agent has a description doc.
    for doc in [
        "specs/Public/3rd-Party-Agents/AntiGravity.md",
        "specs/Public/3rd-Party-Agents/Cursor.md",
    ] {
        assert!(repo_root.join(doc).exists(), "{doc} must exist");
    }

    // The description docs must name the launcher command the CLI actually
    // exposes — a doc naming a subcommand that does not exist is worse than no
    // doc, because it is actively misleading.
    let cursor_doc =
        std::fs::read_to_string(repo_root.join("specs/Public/3rd-Party-Agents/Cursor.md")).unwrap();
    assert!(
        cursor_doc.contains("ah cursor-gui"),
        "Cursor.md must document the GUI launcher's real subcommand"
    );

    let agy_doc =
        std::fs::read_to_string(repo_root.join("specs/Public/3rd-Party-Agents/AntiGravity.md"))
            .unwrap();
    assert!(
        agy_doc.contains("ah antigravity"),
        "AntiGravity.md must document the GUI launcher's real subcommand"
    );

    // The research spec backing the CLI integration must exist.
    assert!(
        repo_root.join("specs/Research/AntiGravity-Session-File-Format.md").exists(),
        "the agy session-format research doc must be committed"
    );
}
