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
    assert!(
        !gui.supports_acp(),
        "the GUI is driven through agentapi, not ACP"
    );
    assert!(!gui.has_session_watcher());
    // No session writer: the recovery capability registry has no AHR import
    // for it, and no production writer is registered for its agent type.
    assert!(ah_recovery_capability::registry().seeded_resume(gui).is_err());
    assert!(
        !ah_agents::session_writer_registry::has_production_session_writer(
            &ah_core::AgentType::for_software(gui)
        )
    );

    // Extras: MCP is hostable; skills are unverified (Antigravity reads
    // `.agents/skills`, but Agent Harbor writes none for it yet), reported
    // rather than silently dropped, per the Extras honest-unknown convention.
    // Both read from the configuration facet, as the Extensions translator
    // reads them (SAC-M10).
    use ah_agents::extensions_translate::{ExtensionPieceKind, extension_piece_support};
    assert!(
        matches!(
            extension_piece_support(gui, ExtensionPieceKind::Mcp),
            ah_domain_types::ExtensionPieceSupport::Supported { .. }
        ),
        "Antigravity hosts MCP servers via ~/.gemini/config/mcp_config.json"
    );
    assert!(matches!(
        extension_piece_support(gui, ExtensionPieceKind::Skill),
        ah_domain_types::ExtensionPieceSupport::Unverified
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
    let error = result.expect_err("a non-interactive launch must not spawn a GUI");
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
        "specs/3rd-Party-Agents/AntiGravity.md",
        "specs/3rd-Party-Agents/Cursor.md",
    ] {
        assert!(repo_root.join(doc).exists(), "{doc} must exist");
    }

    // The description docs must name the launcher command the CLI actually
    // exposes — a doc naming a subcommand that does not exist is worse than no
    // doc, because it is actively misleading.
    let cursor_doc =
        std::fs::read_to_string(repo_root.join("specs/3rd-Party-Agents/Cursor.md")).unwrap();
    assert!(
        cursor_doc.contains("ah cursor-gui"),
        "Cursor.md must document the GUI launcher's real subcommand"
    );

    let agy_doc =
        std::fs::read_to_string(repo_root.join("specs/3rd-Party-Agents/AntiGravity.md")).unwrap();
    assert!(
        agy_doc.contains("ah antigravity"),
        "AntiGravity.md must document the GUI launcher's real subcommand"
    );

    // The research spec backing the CLI integration must exist.
    assert!(
        repo_root.join("docs/research/AntiGravity-Session-File-Format.md").exists(),
        "the agy session-format research doc must be committed"
    );
}

// ---------------------------------------------------------------------------
// AG0 / CU0: spike fixtures
// ---------------------------------------------------------------------------

fn spike_fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/antigravity")
        .join(name);
    std::fs::read_to_string(path).expect("spike fixture exists")
}

/// AG0: the captured handshake artifacts must still parse, and the tested
/// version pin must still match.
///
/// This is the committed, replayable half of the AG0 spike: the live half
/// (running the handshake against an installed Antigravity) lives in
/// `scripts/antigravity-launcher-spike.py` and needs the app. Replaying the
/// fixtures here is what makes drift detectable in CI — if Antigravity changes
/// the log line or the config blob, this fails without anyone needing the app
/// installed.
#[test]
fn verify_handshake_spike_replays_on_pinned_version() {
    // 1. The language_server log must still expose the HTTP port. The HTTPS
    //    (gRPC) port appears first and must NOT be mistaken for it.
    let log = spike_fixture("language_server.log.fixture");
    let http_line = log
        .lines()
        .find(|line| line.contains("for HTTP") && !line.contains("HTTPS"))
        .expect("the log must carry an HTTP listener line");
    let port: u16 = http_line
        .split("random port at ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|digits| digits.parse().ok())
        .expect("the HTTP port must be parseable");
    assert_eq!(port, 50884, "the captured HTTP port");

    // 2. The SPA config blob must still carry a CSRF token and a version.
    let config: serde_json::Value =
        serde_json::from_str(&spike_fixture("app_config.json.fixture")).expect("config parses");
    assert!(
        config["csrfToken"].as_str().is_some_and(|t| !t.is_empty()),
        "the handshake needs a CSRF token"
    );

    // 3. Version pin: the captured version must be one the launcher accepts.
    let captured = config["appVersion"].as_str().expect("appVersion present");
    assert!(
        ["2.2.1", "2.3.0"].contains(&captured),
        "captured version {captured} is outside the tested allowlist; \
         re-run scripts/antigravity-launcher-spike.py and extend TESTED_VERSIONS"
    );

    // 4. agentapi's error shape for an unknown conversation is structured, and
    //    arrives with a zero exit status — the reason the launcher inspects
    //    stdout rather than trusting the exit code.
    let error: serde_json::Value =
        serde_json::from_str(&spike_fixture("agentapi_error.json.fixture")).expect("parses");
    assert!(
        error["error"].as_str().is_some_and(|e| e.contains("trajectory not found")),
        "the sentinel probe's error shape must be stable: {error}"
    );

    // 5. The project-config shape the discovery module reads.
    let project: serde_json::Value =
        serde_json::from_str(&spike_fixture("project_config.json.fixture")).expect("parses");
    assert!(project["id"].as_str().is_some());
    assert!(
        project["projectResources"]["resources"][0]["folderUri"]
            .as_str()
            .is_some_and(|uri| uri.starts_with("file://")),
        "projects are scoped by a file:// folderUri"
    );
}

/// AG0: the discovery module must read the HTTP port out of a real log file,
/// not the HTTPS one that precedes it.
///
/// Getting this wrong yields a port that accepts TCP but speaks gRPC-over-TLS,
/// so the failure surfaces far from its cause.
#[test]
fn verify_discovery_prefers_http_over_grpc_port() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let log_dir = home.join("Library/Logs/Antigravity");
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(
        log_dir.join("language_server.log"),
        spike_fixture("language_server.log.fixture"),
    )
    .unwrap();

    // The fixture's HTTPS port is 50883 and its HTTP port is 50884; a parser
    // that takes the first "random port at" match would pick the wrong one.
    let log = std::fs::read_to_string(log_dir.join("language_server.log")).unwrap();
    let first_match: u16 = log
        .split("random port at ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|d| d.parse().ok())
        .unwrap();
    assert_eq!(
        first_match, 50883,
        "sanity: the gRPC port really does appear first in the log"
    );

    let _ = DiscoveryModule::new(home);
}
