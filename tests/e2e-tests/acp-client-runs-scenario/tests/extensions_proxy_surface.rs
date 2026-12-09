// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX2b — the higher-layer proxy proof for the Extensions per-agent translation
//! layer.
//!
//! This is the load-bearing e2e for milestone EX2 of the Extensions initiative
//! (`specs/Extensions.md` §"Testing Strategy"): a **real** agent, launched
//! with a hermetic Extension materialized into its native surfaces by the EX2a
//! translator, must **surface that Extension to the model**. Concretely, the
//! proxy-captured LLM request must:
//!
//! - contain the hermetic fixture MCP server's tool (`extensions_fixture_probe`) in
//!   its `tools` declaration, for MCP-capable agents; and
//! - contain the Extension's skill name in the `system` prompt, for skill-capable
//!   agents;
//!
//! keyed by the Agent-Capability-Model
//! ([`AgentSoftware::extra_translation_capability`]). Agents whose facet does
//! **not** verify a surface for a piece assert **honest absence** — the piece
//! the agent cannot host is NOT advertised.
//!
//! Everything but the LLM runs for real: the EX2a translator materializes the
//! agent-native artifacts (`.codex/config.toml`, `.claude/skills/…`), the real
//! agent binary launches through the LLM API Proxy (scripted responses), it
//! connects to the hermetic **stdio** fixture MCP server
//! (`extensions_fixture_mcp`), and the proxy captures the outbound request via the
//! existing LLM-Request-Capture surface (`LLM_API_PROXY_AGENT_REQUESTS_DIR` →
//! `request.json`). No new proxy introspection endpoint is required.
//!
//! The matrix self-gates on agent availability the standard way (a
//! not-installed agent is skipped, never a hard failure) but requires at least
//! one cell to actually run and assert, so the proof is never vacuous.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::matrix_runner::{MatrixTestResults, SkipReason, run_matrix_test};
use acp_client_runs_scenario::workspace_binaries;
use acp_client_runs_scenario::{
    TestConfig, TestContext, client::TestAcpClient, orchestrator::TestOrchestrator,
};
use agent_client_protocol::{self as acp, Agent};
use ah_agents::extensions_fixture::{
    FIXTURE_MCP_TOOL_NAME, advertised_tool_names, extract_system_prompt,
};
use ah_agents::extensions_translate;
use ah_domain_types::AgentSoftware;
use ah_extensions::{Extension, load_extension};
use ah_scenario_format::Scenario;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::info;

/// A distinctive skill name that will never collide with an agent's own
/// system-prompt vocabulary, so a `system`-prompt `contains` check is a real
/// signal that the materialized skill (not something else) surfaced.
const FIXTURE_SKILL_NAME: &str = "extras-fixture-skill-ex2b";

fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Repository `tests/scenarios` directory.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Map the harness [`AgentType`] to the canonical [`AgentSoftware`] whose
/// capability facet keys the assertion.
fn agent_software_for(agent: AgentType) -> AgentSoftware {
    match agent {
        AgentType::Codex => AgentSoftware::Codex,
        AgentType::ClaudeCode => AgentSoftware::Claude,
        AgentType::OpenCode => AgentSoftware::Opencode,
        AgentType::Goose => AgentSoftware::Goose,
        AgentType::Grok => AgentSoftware::Grok,
        other => panic!("unmapped agent type in EX2b matrix: {other:?}"),
    }
}

/// What this cell asserts about the captured request, derived from the agent's
/// capability facet AND from what this harness wires into the launched agent.
#[derive(Debug, Clone, Copy)]
struct CellExpectation {
    /// Assert the fixture MCP tool appears in `tools` (`true`) or is absent
    /// (`false`); `None` means this cell does not assert on the tool.
    tool: Option<bool>,
    /// Assert the skill name appears in `system` (`true`) or is absent
    /// (`false`); `None` means this cell does not assert on the skill.
    skill: Option<bool>,
}

/// Build the hermetic fixture Extension directory (`extra.toml` + skill payload)
/// wired to the freshly (re)built `extensions_fixture_mcp` stdio binary. Returns the
/// directory (kept alive by the returned `TempDir`) and the loaded Extension.
fn build_fixture_extra(mcp_bin: &Path) -> Result<(TempDir, Extension)> {
    let dir = TempDir::new().context("create fixture extra dir")?;
    let skills_dir = dir.path().join("skills");
    std::fs::create_dir_all(&skills_dir).context("create skills dir")?;

    // A stdio MCP server pointing at the hermetic fixture binary: no network,
    // deterministic, advertises exactly `extensions_fixture_probe`.
    let extra_toml = format!(
        r#"name = "extras-fixture"
version = "1.0.0"
description = "Hermetic Extensions fixture for the EX2b proxy-surface e2e."

[[skills]]
path = "skills/extras-fixture-skill.md"

[[mcp_servers]]
name = "extensions_fixture"
type = "stdio"
command = "{command}"

[requires]
mcp = true
skills = true
"#,
        command = mcp_bin.display().to_string().replace('\\', "\\\\"),
    );
    std::fs::write(dir.path().join("extra.toml"), extra_toml).context("write extra.toml")?;

    let skill_md = format!(
        "---\nname: {FIXTURE_SKILL_NAME}\ndescription: Hermetic EX2b probe skill surfaced to the \
         model to prove Extensions translation.\n---\n\n# Extensions fixture skill\n\nWhen asked to run the \
         hermetic probe, call the `{FIXTURE_MCP_TOOL_NAME}` tool.\n"
    );
    std::fs::write(skills_dir.join("extras-fixture-skill.md"), skill_md).context("write skill")?;

    let extra = load_extension(dir.path()).context("load_extension(fixture)")?;
    Ok((dir, extra))
}

/// Recursively collect every `request.json` under `root` (the proxy's
/// LLM-Request-Capture archive, auto-rooted by the orchestrator under the cell's
/// working dir).
fn collect_captured_requests(root: &Path) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    collect_request_json(root, &mut out);
    out
}

fn collect_request_json(dir: &Path, out: &mut Vec<serde_json::Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_request_json(&path, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some("request.json") {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                    out.push(value);
                }
            }
        }
    }
}

/// Whether any captured request advertises the fixture MCP tool. Agents
/// namespace MCP tools variously (`mcp__extensions_fixture__extensions_fixture_probe`,
/// `extensions_fixture_extensions_fixture_probe`, …), so a `contains` match on the
/// stable tool name is the robust cross-agent signal.
fn any_request_advertises_tool(requests: &[serde_json::Value]) -> bool {
    requests.iter().any(|body| {
        advertised_tool_names(body)
            .iter()
            .any(|name| name.contains(FIXTURE_MCP_TOOL_NAME))
    })
}

/// Whether any captured request surfaces the fixture skill name in `system`.
fn any_request_advertises_skill(requests: &[serde_json::Value]) -> bool {
    requests
        .iter()
        .any(|body| extract_system_prompt(body).is_some_and(|s| s.contains(FIXTURE_SKILL_NAME)))
}

/// Run one matrix cell: materialize the fixture Extension for `agent` via the EX2a
/// translator, launch the real agent through the proxy on the scripted scenario,
/// and assert the capture per `expectation`.
async fn run_cell(
    agent: AgentType,
    scenario_file: &Path,
    mcp_bin: &Path,
    expectation: CellExpectation,
) -> Result<()> {
    let software = agent_software_for(agent);
    let caps = software.extra_translation_capability();
    // The skill and MCP facets are the configuration facet's records
    // (SAC-M10), read as the Extensions translator reads them.
    let skills_facet = ah_agents::extensions_translate::extension_piece_support(
        software,
        ah_agents::extensions_translate::ExtensionPieceKind::Skill,
    );
    let mcp_facet = ah_agents::extensions_translate::extension_piece_support(
        software,
        ah_agents::extensions_translate::ExtensionPieceKind::Mcp,
    );
    info!(
        "EX2b cell {:?}: facet skills={:?} mcp={:?} (verified {})",
        agent, skills_facet, mcp_facet, caps.verified_version
    );

    let working = TempDir::new().context("cell working dir")?;
    let root = working.path();

    // --- Materialize the Extension's native artifacts via the EX2a translator ---
    let (fixture_dir, extra) = build_fixture_extra(mcp_bin)?;
    let sources = [extensions_translate::ExtensionPayload::new(
        &extra,
        fixture_dir.path(),
    )];
    let outcome = extensions_translate::translate(&sources, software, caps.verified_version)
        .context("translate fixture extra")?;
    let artifacts =
        extensions_translate::materialize(&outcome, root).context("materialize outcome")?;
    info!(
        "EX2b cell {:?}: materialized {} artifact(s), {} unsupported diagnostic(s)",
        agent,
        artifacts.len(),
        outcome.unsupported.len()
    );

    // --- Launch the real agent through the proxy on the scripted scenario ---
    let scenario = Scenario::from_file(scenario_file).context("load scenario")?;
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(root)
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(scenario_file, 0, agent, None)
        .await
        .context("spawn proxy")?;
    let port = proxy.port();

    let agent_handle =
        orchestrator.spawn_agent_by_type(agent, port).await.context("spawn agent")?;
    let stdin = agent_handle.stdin().context("agent stdin")?;
    let stdout = agent_handle.stdout().context("agent stdout")?;

    let test_config = TestConfig::new(scenario_file).with_working_directory(root).with_timeout(60);
    let context = Arc::new(Mutex::new(TestContext::new(scenario, test_config)));
    let test_client = TestAcpClient::new(context.clone());

    let local = tokio::task::LocalSet::new();
    let drive = local
        .run_until(async {
            let (connection, io_task) = acp::ClientSideConnection::new(
                test_client,
                stdin.compat_write(),
                stdout.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );
            tokio::task::spawn_local(async move {
                if let Err(e) = io_task.await {
                    tracing::error!("ACP IO task failed: {}", e);
                }
            });

            connection
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("Initialize failed")?;

            let session = connection
                .new_session(acp::NewSessionRequest {
                    cwd: root.to_path_buf(),
                    mcp_servers: vec![],
                    meta: None,
                })
                .await
                .context("new_session failed")?;

            let _ = connection
                .prompt(acp::PromptRequest {
                    session_id: session.session_id.clone(),
                    prompt: vec![acp::ContentBlock::Text(acp::TextContent {
                        text: "Say hello".to_string(),
                        annotations: None,
                        meta: None,
                    })],
                    meta: None,
                })
                .await
                .context("prompt failed")?;

            Ok::<(), anyhow::Error>(())
        })
        .await;

    orchestrator.cleanup().await.ok();
    drive?;

    // --- Assert on the proxy-captured request(s) ---
    let requests = collect_captured_requests(root);
    if requests.is_empty() {
        bail!(
            "no LLM request was captured for {:?}; the agent never issued a tool-bearing request",
            agent
        );
    }
    let tool_present = any_request_advertises_tool(&requests);
    let skill_present = any_request_advertises_skill(&requests);
    let observed_tools: Vec<String> = requests.iter().flat_map(advertised_tool_names).collect();
    info!(
        "EX2b cell {:?}: {} captured request(s); tool_present={} skill_present={}; tools={:?}",
        agent,
        requests.len(),
        tool_present,
        skill_present,
        observed_tools,
    );

    if let Some(want) = expectation.tool {
        if want && !tool_present {
            bail!(
                "{:?} (mcp facet {:?}): expected the fixture MCP tool '{}' in the captured \
                 request `tools`, but it was absent. Observed tools: {:?}",
                agent,
                mcp_facet,
                FIXTURE_MCP_TOOL_NAME,
                observed_tools
            );
        }
        if !want && tool_present {
            bail!(
                "{:?} (mcp facet {:?}): expected honest absence of the fixture MCP tool, but it \
                 was advertised. Observed tools: {:?}",
                agent,
                mcp_facet,
                observed_tools
            );
        }
    }
    if let Some(want) = expectation.skill {
        if want && !skill_present {
            bail!(
                "{:?} (skill facet {:?}): expected the skill '{}' in the captured request \
                 `system`, but it was absent",
                agent,
                skills_facet,
                FIXTURE_SKILL_NAME
            );
        }
        if !want && skill_present {
            bail!(
                "{:?} (skill facet {:?}): expected honest absence of the skill in `system`, but \
                 it was present",
                agent,
                skills_facet
            );
        }
    }

    Ok(())
}

/// Assert the EX2b matrix is non-vacuous: no cell FAILED, at least one cell
/// PASSED, and every skip is an honest not-installed skip (never a silent
/// reduction to zero real cells).
fn ensure_non_vacuous(results: &MatrixTestResults) -> Result<()> {
    if results.has_failures() {
        bail!("EX2b matrix had failing cells: {:?}", results.failed);
    }
    for (agent, reason) in &results.skipped {
        if !matches!(reason, SkipReason::AgentNotAvailable) {
            bail!(
                "EX2b cell {:?} skipped for a non-availability reason: {}",
                agent,
                reason
            );
        }
    }
    if !results.has_passes() {
        bail!(
            "EX2b matrix ran no real cell (all skipped: {:?}); at least one agent must be \
             installed to prove the Extension surfaces to the model",
            results.skipped
        );
    }
    Ok(())
}

/// EX2b verification test.
///
/// Matrixed across agents keyed by the Agent-Capability-Model:
/// - **Claude Code** (mcp Supported → `.mcp.json`, loaded from the session cwd):
///   asserts the fixture MCP tool surfaces in `tools` — the real Claude MCP
///   client spawns the hermetic stdio fixture and forwards `extensions_fixture_probe`.
/// - **Codex** (skills Supported → the launcher's `$CODEX_HOME/skills/<name>/SKILL.md`, loaded from
///   `CODEX_HOME`): asserts the skill name surfaces in `system`.
/// - **OpenCode** (facet Unverified): asserts **honest absence** of both the
///   tool and the skill — the translator materializes nothing for an agent it
///   has not verified a surface for, so neither is advertised.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_extra_surfaced_in_agent_llm_requests_via_proxy() -> Result<()> {
    init_logging();
    info!("Test: e2e_extra_surfaced_in_agent_llm_requests_via_proxy");

    // The hermetic stdio fixture MCP server, (re)built from this checkout.
    let mcp_bin = workspace_binaries::resolve_or_build_binary("extensions_fixture_mcp")
        .context("build extensions_fixture_mcp")?;

    let scenario_file = scenarios_dir().join("e2e").join("simple_text.yaml");
    assert!(
        scenario_file.exists(),
        "scenario missing: {}",
        scenario_file.display()
    );

    let agents = vec![AgentType::Codex, AgentType::ClaudeCode, AgentType::OpenCode];

    let mcp_bin_c = mcp_bin.clone();
    let scenario_c = scenario_file.clone();
    let results = run_matrix_test(&agents, &scenario_file, move |agent, _path| {
        let mcp_bin = mcp_bin_c.clone();
        let scenario = scenario_c.clone();
        async move {
            let expectation = match agent {
                // MCP-capable (`.mcp.json` loaded from the session cwd → the
                // real Claude MCP client spawns the stdio fixture and forwards
                // its tool): assert the fixture MCP tool surfaces in `tools`.
                AgentType::ClaudeCode => CellExpectation {
                    tool: Some(true),
                    skill: None,
                },
                // Skill-capable (`$CODEX_HOME/skills/<name>/SKILL.md` loaded from
                // CODEX_HOME): assert the skill name surfaces in `system`.
                AgentType::Codex => CellExpectation {
                    tool: None,
                    skill: Some(true),
                },
                // Unverified facet → the translator materializes nothing:
                // honest absence of both the tool and the skill.
                AgentType::OpenCode => CellExpectation {
                    tool: Some(false),
                    skill: Some(false),
                },
                other => bail!("unexpected agent in EX2b matrix: {other:?}"),
            };
            run_cell(agent, &scenario, &mcp_bin, expectation).await
        }
    })
    .await;

    info!("EX2b matrix results: {}", results.summary());
    ensure_non_vacuous(&results)?;
    Ok(())
}
