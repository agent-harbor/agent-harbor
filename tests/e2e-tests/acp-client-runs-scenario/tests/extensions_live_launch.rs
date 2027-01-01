// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX4b — THE FLAGSHIP e2e for the Extensions initiative (milestone `EX4:
//! Resolve & Inject at Agent Launch`).
//!
//! This drives the **real `ah` binary end-to-end** so the production launch
//! path (`AgentStartArgs::run` → `apply_launch_extras`) performs the full
//! EX4a machinery for real: resolve the effective Extension set from the layered
//! `[extensions] default` config under the EX3 monotonic floor, materialize the
//! per-agent native artifacts on the local executor, inject the `figma-pat`
//! vault credential into the launched agent's session sandbox, record
//! effective-set provenance, and (finally) launch a **real agent** whose LLM
//! traffic is routed through the **LLM API Proxy** (scripted responses) so the
//! proxy-captured request can be inspected.
//!
//! In an isolated `AH_HOME` against a **test vault**, per cell:
//!
//! 1. A hermetic figma-wireframing-style Extension is added from a directory under
//!    `$AH_HOME/extras/` — a skill + the hermetic stdio fixture MCP server
//!    (`extensions_fixture_mcp`, advertising `extensions_fixture_probe`) + a
//!    `figma-pat` credential injected as env `FIGMA_API_KEY`. It is configured
//!    as a **trusted user-scope default** (`[extensions] default` in
//!    `$AH_HOME/config.toml`) — a privileged, credential-bearing Extension can only
//!    be a default at a trusted scope; a repo/workspace scope self-granting it
//!    is clamped by the EX3 monotonic floor (that fail-closed guarantee is
//!    proven by `verify_launch_fails_closed_on_withheld_extra`).
//! 2. The `figma-pat` secret is sealed into the test vault at
//!    `$AH_HOME/credentials`.
//! 3. `ah <agent> --non-interactive --llm-api <proxy>` launches the real agent
//!    end-to-end; the production resolve→materialize→inject runs.
//!
//! The assertions come in two tiers.
//!
//! **Tier 1 — launch-machinery guarantees (every cell, capture-independent).**
//! The real `ah <agent>` launch of the credential-bearing Extension:
//! - succeeds (fail-closed injection did NOT trip — the vault secret resolved);
//! - records **effective-set provenance** (`effective-set.json` under the
//!   session home) listing the Extension + its `env:FIGMA_API_KEY` credential scope,
//!   with **no secret material**;
//! - leaves the credential **absent from the repo tree** (the secret lands only
//!   in the agent's child env, never on disk); and
//! - a second `ah <agent> --without figma-wireframing` launch (separate session
//!   home) **removes** the Extension — the effective set resolves empty, so no
//!   provenance for the Extension is recorded.
//!
//! **Tier 2 — the load-bearing model-facing proof.** Keyed by the target's
//! Agent-Capability-Model facet:
//! - **Claude Code (MCP)** — the proxy-captured LLM request advertises the
//!   fixture MCP tool (`extensions_fixture_probe`) in `tools`, the `.mcp.json` is
//!   materialized in the session working copy, and the injected `FIGMA_API_KEY`
//!   is **observed by the agent-spawned fixture MCP server** (which inherits the
//!   agent's env) — proving the credential reached the session sandbox. The
//!   `--without` launch then makes the tool **disappear** from the captured
//!   requests.
//! - **Codex (skills + MCP)** — the Extension's skill (`SKILL.md`) AND MCP config
//!   (`[mcp_servers.extensions_fixture]`) are materialized into the SAME isolated
//!   `CODEX_HOME` Codex actually reads, and Codex is shown to consume that home
//!   (it seeds its own `.system` skills + a `[projects]` trust entry there). This
//!   is the deterministic proof of the EX4 materialization-root fix. Codex's
//!   model-facing skill surface is then HARD-ASSERTED: the Extension's skill name +
//!   description surface in the model's instruction surface of a real
//!   proxy-captured request (the on-disk skill catalog, rendered into a developer
//!   block). This is deterministic — see below for why.
//!
//! The matrix self-gates on agent availability the standard way (a not-installed
//! agent is skipped, never a hard failure) but requires ≥1 real cell to run and
//! assert, so the proof is never vacuous.
//!
//! ## The EX4 Codex materialization-root fix
//!
//! `ah codex --home-isolation host --llm-api …` launches Codex under a
//! **freshly generated, per-launch isolated `CODEX_HOME`**
//! (`~/.cache/agent-harbor/codex-custom-api-homes/<uuid>`, chosen inside
//! `CodexAgent::prepare_launch` because a custom API endpoint requires ApiKey
//! auth, not the host's OAuth `auth.json`). Previously `prepare_launch` wrote the
//! Extension's skill / MCP config under `config.home_dir/.codex` — a *different* home
//! than the UUID `CODEX_HOME` Codex actually reads — so neither reached Codex.
//! The fix finalizes that isolated `CODEX_HOME` up front and materializes
//! **every** session artifact (the Extension skill + the MCP `config.toml`) into it,
//! so Codex reads them (proven by this cell). It also routes a non-interactive
//! custom-`--llm-api` launch over the plain **HTTP Responses** wire (disabling
//! Codex's OpenAI-specific WebSocket Responses variant): a custom endpoint speaks
//! HTTP Responses, and the WebSocket path's recorded request omits the on-disk
//! skill catalog. Against a real HTTP endpoint this reliably surfaces the skill
//! name in the request `system`.
//!
//! ## Honest scope notes (Codex's model-facing surface)
//!
//! - **Codex meta-tool tool set is model-forced (not a flat single-agent loop).**
//!   Through this harness's LLM API Proxy — and, verified by direct
//!   reproduction, against any endpoint — Codex 0.144.1 on its default model
//!   (`gpt-5.6-sol`) drives a Responses "code mode" turn whose top-level `tools`
//!   are the orchestration meta-tools (`exec` / `wait` / `request_user_input` /
//!   `collaboration`). This is chosen by the model's baked-in metadata
//!   (`ModelInfo.multi_agent_version` + code-mode), NOT by config: a fresh
//!   top-level `codex exec` leaves the session's multi-agent version unset, so
//!   `resolve_multi_agent_version_for_model` uses the model metadata, which
//!   overrides `features.multi_agent` / `features.multi_agent_v2`. Empirically
//!   `--disable multi_agent`/`--disable multi_agent_v2` do NOT remove the
//!   `collaboration` tool. There is therefore no SUPPORTED config/flag that pins
//!   an AH-managed headless Codex launch to a flat single-agent loop, so the
//!   shared production launcher is intentionally left unchanged. Crucially this
//!   does not matter for the skill proof: the meta-tool loop is about the TOOL
//!   surface, while the skill catalog lives in the INSTRUCTION surface.
//! - **The skill catalog is deterministic (no async race).** Codex loads the
//!   on-disk skill catalog (`CODEX_HOME/skills/*`) synchronously — it is awaited
//!   at session init and re-rendered into a developer instruction block every
//!   turn. So the Extension's skill name + description reach the model reliably; the
//!   Codex cell HARD-ASSERTS this. (The earlier "nondeterministic omission"
//!   diagnosis was an artifact of a first-developer-block-only extractor: in code
//!   mode the first developer block is base instructions and the skill catalog is
//!   a *later* developer block, so the old helper missed it. `extract_system_
//!   prompt` now concatenates every system/developer/instruction block.)
//! - **Codex MCP tool.** Codex hosts the fixture MCP server (materialized into
//!   `CODEX_HOME`), but Codex defers MCP tools (`tool_search_always_defer_mcp_
//!   tools`, an always-on stub on this version) so the fixture tool does not
//!   appear in the top-level request `tools`. The MCP-tool-in-`tools` surface is
//!   proven by the Claude cell.
//! - **OpenCode.** Its capability facet is Unverified, so the translator
//!   materializes nothing model-facing; and `ah opencode --llm-api …` did not
//!   emit a proxy-captured request in this environment, so there is no request
//!   to assert honest-absence over. OpenCode therefore asserts Tier 1 only.
//!
//! Also: the RAII `ExtensionsTeardownGuard` removes materialized artifacts when the
//! launch process unwinds, but the foreground `ah <agent>` path `exec()`s (or
//! `std::process::exit()`s) the process, so Drop is bypassed and the artifacts
//! persist under the isolated home until it is reclaimed. The flagship proves
//! **removal** via a fresh-session `--without` launch (the effective set
//! resolves empty → nothing materializes / no provenance) rather than in-place
//! teardown of a foreground exec; the guard's teardown-on-drop is covered by the
//! EX4a unit test `test_launch_materialize_then_teardown_leaves_clean_tree`.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::matrix_runner::{MatrixTestResults, SkipReason, run_matrix_test};
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::workspace_binaries;
use ah_agents::extensions_fixture::{FIXTURE_MCP_TOOL_NAME, advertised_tool_names};
use ah_domain_types::AgentSoftware;
use ah_vault::Vault;
use anyhow::{Context, Result, bail};
use tempfile::TempDir;
use tokio::process::Command as TokioCommand;
use tracing::info;

/// A distinctive skill name that never collides with an agent's own
/// system-prompt vocabulary, so a `system`-prompt `contains` check is a real
/// signal that the materialized skill (not something else) surfaced.
const FIXTURE_SKILL_NAME: &str = "extras-fixture-skill-ex4b";

/// The Extension's name (its store directory + the `[extensions] default` reference).
const EXTRA_NAME: &str = "figma-wireframing";

/// The sealed figma-pat secret. Distinctive so a repo-tree grep is meaningful.
const FIGMA_SECRET: &str = "figd_EX4B-REAL-figma-secret-do-not-leak-9f3a2b71";

/// The passphrase that unlocks the test vault (delivered to `ah` via
/// `AH_VAULT_PASSPHRASE`).
const VAULT_PASSPHRASE: &str = "ex4b-flagship-vault-passphrase";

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
        other => panic!("unmapped agent type in EX4b matrix: {other:?}"),
    }
}

/// The `ah <launcher>` subcommand name for this agent.
fn launcher_subcommand(agent: AgentType) -> &'static str {
    match agent {
        AgentType::Codex => "codex",
        AgentType::ClaudeCode => "claude",
        AgentType::OpenCode => "opencode",
        other => panic!("unmapped agent type in EX4b matrix: {other:?}"),
    }
}

/// The `--llm-api` base URL for this agent. Anthropic (Claude) appends
/// `/v1/messages` itself, so its base must NOT carry `/v1`; the OpenAI-style
/// agents (Codex, OpenCode) take the `/v1` base.
fn llm_api_url(agent: AgentType, port: u16) -> String {
    match agent {
        AgentType::ClaudeCode => format!("http://localhost:{port}"),
        _ => format!("http://localhost:{port}/v1"),
    }
}

/// What a cell asserts beyond the Tier-1 launch-machinery guarantees (which
/// every cell asserts). See the module docs for why Tier 2 is MCP-cell-only.
#[derive(Debug, Clone, Copy)]
enum CellSurface {
    /// MCP-capable cell (Claude Code): assert the full model-facing proof — the
    /// fixture MCP tool surfaces in the captured `tools`, `.mcp.json` is
    /// materialized, the injected `FIGMA_API_KEY` is observed by the
    /// agent-spawned MCP server, and `--without` removes the tool from requests.
    Mcp,
    /// Skill-capable cell (Codex): assert the Extension's skill + MCP config are
    /// materialized into the isolated `CODEX_HOME` Codex actually reads (the EX4
    /// materialization-root fix), that Codex consumes that home, AND that the
    /// skill surfaces (name + description) in the model's instruction surface of a
    /// real proxy-captured request (the on-disk skill catalog rendered into a
    /// developer block) — a deterministic hard assertion (see module docs).
    Skill,
    /// Unverified facet (OpenCode): Tier 1 only (nothing model-facing).
    MachineryOnly,
}

/// Minimal git repo so `ah --working-copy in-place` has a clean starting point.
fn init_git_workspace(workspace: &Path) -> Result<()> {
    std::fs::create_dir_all(workspace)?;
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(workspace)
            .reliable_output()
    };
    let git_init = run(&["init"])?;
    if !git_init.status.success() {
        bail!(
            "git init failed: {}",
            String::from_utf8_lossy(&git_init.stderr)
        );
    }
    let _ = run(&["config", "user.email", "test@test.local"]);
    let _ = run(&["config", "user.name", "Test User"]);
    let _ = run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(workspace.join(".gitkeep"), "")?;
    let _ = run(&["add", "."]);
    let _ = run(&["-c", "commit.gpgsign=false", "commit", "-m", "initial"]);
    let _ = run(&["branch", "-M", "main"]);
    Ok(())
}

/// Write the figma-wireframing-style Extension source tree under
/// `$AH_HOME/extras/<EXTRA_NAME>/`: an `extra.toml` (skill + hermetic stdio
/// fixture MCP + `figma-pat` env credential) plus the skill payload. The MCP
/// server carries `AH_EXTRAS_FIXTURE_ENV_DUMP=<dump_path>` so the fixture MCP,
/// spawned by an MCP-capable agent, records the injected `FIGMA_API_KEY`.
fn write_extra_source(extras_root: &Path, mcp_bin: &Path, dump_path: &Path) -> Result<()> {
    let dir = extras_root.join(EXTRA_NAME);
    let skills_dir = dir.join("skills");
    std::fs::create_dir_all(&skills_dir).context("create extra skills dir")?;

    let extra_toml = format!(
        r#"name = "{EXTRA_NAME}"
version = "1.0.0"
description = "Hermetic figma-wireframing-style Extension for the EX4b flagship e2e."

[[skills]]
path = "skills/{EXTRA_NAME}.md"

[[mcp_servers]]
name = "extensions_fixture"
type = "stdio"
command = "{command}"
env = {{ AH_EXTRAS_FIXTURE_ENV_DUMP = "{dump}" }}

[[credentials]]
name = "figma-pat"
kind = "bearer_token"
inject_as = {{ env = "FIGMA_API_KEY" }}

[requires]
mcp = true
skills = true
"#,
        command = mcp_bin.display().to_string().replace('\\', "\\\\"),
        dump = dump_path.display().to_string().replace('\\', "\\\\"),
    );
    std::fs::write(dir.join("extra.toml"), extra_toml).context("write extra.toml")?;

    let skill_md = format!(
        "---\nname: {FIXTURE_SKILL_NAME}\ndescription: Hermetic EX4b figma-wireframing probe skill \
         surfaced to the model to prove Extensions injection at launch.\n---\n\n# Figma wireframing \
         fixture skill\n\nWhen asked to run the hermetic probe, call the `{FIXTURE_MCP_TOOL_NAME}` \
         tool.\n"
    );
    std::fs::write(skills_dir.join(format!("{EXTRA_NAME}.md")), skill_md).context("write skill")?;
    // Recorded as signed: a launch without a sandbox is refused with another.
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(&dir)
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(&dir)?;
    Ok(())
}

/// Seal the `figma-pat` service credential into the test vault at
/// `$AH_HOME/credentials`, keyed by payload `name` (how the launch injector
/// resolves it).
fn seal_vault(ah_home: &Path) -> Result<()> {
    let vault_dir = ah_home.join("credentials");
    std::fs::create_dir_all(&vault_dir).context("create vault dir")?;
    let mut vault = Vault::open(&vault_dir);
    vault.create(VAULT_PASSPHRASE).context("create vault")?;
    let payload = serde_json::to_vec(&serde_json::json!({
        "name": "figma-pat",
        "service": "figma",
        "kind": "bearer_token",
        "secret": FIGMA_SECRET,
    }))?;
    vault
        .seal_service_credential("figma-pat", "figma", &payload)
        .context("seal figma-pat")?;
    Ok(())
}

/// Recursively collect every `request.json` under `root` (the proxy's
/// LLM-Request-Capture archive, auto-rooted under the orchestrator working dir).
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

/// Whether any captured request advertises the fixture MCP tool (agents
/// namespace MCP tools variously, so `contains` on the stable name is robust).
fn any_request_advertises_tool(requests: &[serde_json::Value]) -> bool {
    requests.iter().any(|body| {
        advertised_tool_names(body)
            .iter()
            .any(|name| name.contains(FIXTURE_MCP_TOOL_NAME))
    })
}

/// Find the first file named `name` anywhere under `root`.
fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().and_then(|n| n.to_str()) == Some(name) {
            return Some(path);
        }
    }
    None
}

/// Find the first directory named `name` anywhere under `root`.
fn find_dir(root: &Path, name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some(name) {
                return Some(path);
            }
            if let Some(found) = find_dir(&path, name) {
                return Some(found);
            }
        }
    }
    None
}

/// The first child directory of `dir` (sorted), if any.
fn first_subdir(dir: &Path) -> Option<PathBuf> {
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    subdirs.into_iter().next()
}

/// Whether the secret bytes appear anywhere in the repo working copy.
fn tree_contains_secret(root: &Path, secret: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some(".git") {
                continue;
            }
            if tree_contains_secret(&path, secret) {
                return true;
            }
        } else if let Ok(bytes) = std::fs::read(&path) {
            if bytes.windows(secret.len()).any(|window| window == secret.as_bytes()) {
                return true;
            }
        }
    }
    false
}

/// Drive one real `ah <agent>` launch end-to-end through the proxy and return
/// the captured LLM request bodies. `ah_home` carries the extras store, the
/// vault, and the user-scope `[extensions] default`. `without` requests
/// `--without <EXTRA_NAME>`.
async fn drive_ah_launch(
    agent: AgentType,
    ah_home: &Path,
    fake_home: &Path,
    workspace: &Path,
    capture_root: &Path,
    without: bool,
) -> Result<Vec<serde_json::Value>> {
    init_git_workspace(workspace)?;
    std::fs::create_dir_all(capture_root)?;

    let scenario_file = scenarios_dir().join("launcher").join("basic_launcher.yaml");
    if !scenario_file.exists() {
        bail!("scenario missing: {}", scenario_file.display());
    }

    // Proxy rooted at `capture_root` so its auto-provisioned
    // LLM-Request-Capture archive lands where we scan for `request.json`.
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(capture_root)
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, 0, agent, None)
        .await
        .context("spawn proxy")?;
    let port = proxy.port();

    let ah_bin = workspace_binaries::resolve_or_build_binary("ah").context("resolve ah binary")?;
    let url = llm_api_url(agent, port);

    let mut cmd = TokioCommand::new(&ah_bin);
    cmd.arg(launcher_subcommand(agent))
        .arg("--non-interactive")
        .arg("--no-sandbox")
        .arg("--home-isolation")
        .arg("host")
        .arg("--working-copy")
        .arg("in-place")
        .arg("--llm-api")
        .arg(&url)
        .arg("--llm-api-key")
        .arg("ex4b-test-key")
        .arg("--cwd")
        .arg(workspace);
    if without {
        cmd.arg("--without").arg(EXTRA_NAME);
    }
    cmd.arg("Say hello");

    cmd.env("NO_COLOR", "1")
        .env("AH_HOME", ah_home)
        .env("_AH_TEST_HOME", fake_home)
        .env("HOME", fake_home)
        .env("USERPROFILE", fake_home)
        .env("AH_VAULT_PASSPHRASE", VAULT_PASSPHRASE)
        // Kill Claude Code's ~120s statsig/telemetry blocking call so the
        // headless launch terminates promptly (the harness's own Claude cell
        // sets this too). Harmless for the other agents.
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let child = cmd.spawn().context("spawn ah")?;
    let output =
        match tokio::time::timeout(Duration::from_secs(180), child.wait_with_output()).await {
            Ok(result) => result.context("run ah")?,
            Err(_) => {
                orchestrator.cleanup().await.ok();
                bail!("`ah {}` timed out after 180s", launcher_subcommand(agent));
            }
        };

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    orchestrator.cleanup().await.ok();

    info!(
        "EX4b {:?} launch (without={without}) exit={:?}",
        agent,
        output.status.code()
    );
    if !output.status.success() {
        bail!(
            "`ah {}` (without={without}) failed with {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            launcher_subcommand(agent),
            output.status.code(),
            stdout,
            stderr
        );
    }

    Ok(collect_captured_requests(capture_root))
}

/// Whether the effective-set provenance under `home` lists the Extension.
fn provenance_lists_extra(home: &Path) -> Result<bool> {
    match find_file(home, "effective-set.json") {
        None => Ok(false),
        Some(path) => {
            let text = std::fs::read_to_string(&path).context("read provenance")?;
            if text.contains(FIGMA_SECRET) {
                bail!(
                    "provenance leaked the secret material at {}",
                    path.display()
                );
            }
            Ok(text.contains(EXTRA_NAME))
        }
    }
}

/// Run one matrix cell: a real `ah <agent>` launch of the figma-wireframing
/// Extension through the proxy. Every cell asserts the Tier-1 launch-machinery
/// guarantees; the MCP-capable cell additionally asserts the Tier-2 model-facing
/// proof (see module docs).
async fn run_cell(agent: AgentType, mcp_bin: &Path, surface: CellSurface) -> Result<()> {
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
        "EX4b cell {:?}: facet skills={:?} mcp={:?} (verified {}); surface={:?}",
        agent, skills_facet, mcp_facet, caps.verified_version, surface
    );

    let root = TempDir::new().context("cell root")?;
    let ah_home = root.path().join("ah-home");
    let home_a = root.path().join("home-active");
    let home_b = root.path().join("home-without");
    let dump_path = root.path().join("figma-env-dump.txt");
    std::fs::create_dir_all(ah_home.join("extras")).context("create extras store")?;
    std::fs::create_dir_all(&home_a).context("create active home")?;
    std::fs::create_dir_all(&home_b).context("create without home")?;

    // --- Add the Extension from a directory under the isolated AH_HOME ---
    write_extra_source(&ah_home.join("extras"), mcp_bin, &dump_path)?;

    // --- Trusted user-scope default (survives the monotonic floor) ---
    std::fs::write(
        ah_home.join("config.toml"),
        format!("[extensions]\ndefault = [\"{EXTRA_NAME}\"]\n"),
    )
    .context("write user config")?;

    // --- Seal the figma-pat into the test vault ---
    seal_vault(&ah_home)?;

    // ==================================================================
    // Launch A: the trusted user-default Extension is active.
    // ==================================================================
    let ws_a = root.path().join("ws-active");
    let cap_a = root.path().join("cap-active");
    // A successful return means the launch exited 0 — i.e. fail-closed
    // credential injection did NOT trip, so the vault secret resolved and was
    // injected into the agent's child env. (Tier 1: launch + injection.)
    let requests_a = drive_ah_launch(agent, &ah_home, &home_a, &ws_a, &cap_a, false).await?;

    // Tier 1 — (a) effective-set provenance under the session home lists the
    // Extension + its credential scope, with no secret material.
    let prov_path = find_file(&home_a, "effective-set.json").ok_or_else(|| {
        anyhow::anyhow!(
            "{:?}: no effective-set.json provenance under {}; the launch-time resolver did not \
             record the effective set",
            agent,
            home_a.display()
        )
    })?;
    let prov_text = std::fs::read_to_string(&prov_path).context("read provenance")?;
    if !prov_text.contains(EXTRA_NAME) {
        bail!(
            "{:?}: provenance does not list the Extension '{EXTRA_NAME}': {prov_text}",
            agent
        );
    }
    if !prov_text.contains("env:FIGMA_API_KEY") {
        bail!(
            "{:?}: provenance does not record the figma-pat credential scope (env:FIGMA_API_KEY): \
             {prov_text}",
            agent
        );
    }
    if prov_text.contains(FIGMA_SECRET) {
        bail!("{:?}: provenance leaked the secret material", agent);
    }
    info!(
        "EX4b cell {:?}: Tier 1 effective-set provenance OK ({})",
        agent,
        prov_path.display()
    );

    // Tier 1 — (b) the credential secret is ABSENT from the repo working copy.
    // Secrets land only in the agent's child env, never on disk in the repo.
    if tree_contains_secret(&ws_a, FIGMA_SECRET) {
        bail!(
            "{:?}: the figma-pat secret leaked into the repo tree at {}",
            agent,
            ws_a.display()
        );
    }
    info!(
        "EX4b cell {:?}: Tier 1 secret absent from the repo tree",
        agent
    );

    // --- Tier 2 / per-surface assertions on the active launch ---
    let tool_present = any_request_advertises_tool(&requests_a);
    let observed_tools: Vec<String> = requests_a.iter().flat_map(advertised_tool_names).collect();
    info!(
        "EX4b cell {:?}: {} captured request(s); tool_present={}; tools={:?}",
        agent,
        requests_a.len(),
        tool_present,
        observed_tools
    );

    match surface {
        CellSurface::Mcp => {
            // The load-bearing model-facing proof: the fixture MCP tool surfaces
            // in the captured `tools`.
            if !tool_present {
                bail!(
                    "{:?} (mcp {:?}): expected the fixture MCP tool '{}' in the captured request \
                     `tools`, but it was absent. Observed: {:?}",
                    agent,
                    mcp_facet,
                    FIXTURE_MCP_TOOL_NAME,
                    observed_tools
                );
            }
            // Artifacts materialized on the executor.
            if find_file(&ws_a, ".mcp.json").is_none() {
                bail!(
                    "{:?}: expected a materialized .mcp.json in the session working copy",
                    agent
                );
            }
            // Credential injected into the sandbox: the agent-spawned fixture MCP
            // (which inherits the agent's env) observed the injected secret.
            let dumped = std::fs::read_to_string(&dump_path).with_context(|| {
                format!(
                    "{agent:?}: the fixture MCP did not record the injected credential at {} — the \
                     figma-pat was not injected into the agent session sandbox",
                    dump_path.display()
                )
            })?;
            if dumped.trim() != FIGMA_SECRET {
                bail!(
                    "{:?}: the fixture MCP observed FIGMA_API_KEY={:?}, expected the injected secret",
                    agent,
                    dumped.trim()
                );
            }
            info!(
                "EX4b cell {:?}: Tier 2 — MCP tool surfaced + figma-pat injected + visible to the \
                 agent sandbox",
                agent
            );
        }
        CellSurface::Skill => {
            // The load-bearing proof of the EX4 materialization-root fix: the
            // Extension's skill AND MCP config are materialized into the SAME isolated
            // `CODEX_HOME` Codex actually reads for a host-home custom-API launch
            // — NOT `config.home_dir/.codex`. `ah codex --home-isolation host
            // --llm-api` rebinds `CODEX_HOME` to a freshly generated
            // `<home>/.cache/agent-harbor/codex-custom-api-homes/<uuid>` inside
            // `CodexAgent::prepare_launch` (a custom endpoint requires ApiKey
            // auth, not the host's OAuth `auth.json`). Before the fix the seam +
            // `prepare_launch` wrote the skill/MCP under `config.home_dir/.codex`,
            // a DIFFERENT home Codex never read, so nothing surfaced. This cell
            // proves the fix at the home Codex consumes (the foreground exec
            // bypasses teardown, so the home persists for inspection).
            let codex_home = find_dir(&home_a, "codex-custom-api-homes")
                .and_then(|base| first_subdir(&base))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "{:?}: no isolated CODEX_HOME was materialized under {} — the host-home \
                         custom-API launch did not create codex-custom-api-homes/<uuid>",
                        agent,
                        home_a.display()
                    )
                })?;
            let skill_md = codex_home.join("skills").join(FIXTURE_SKILL_NAME).join("SKILL.md");
            if !skill_md.is_file() {
                bail!(
                    "{:?}: the Extension skill was NOT materialized into the CODEX_HOME Codex reads \
                     (expected {}); the materialization-root fix regressed",
                    agent,
                    skill_md.display()
                );
            }
            let skill_body = std::fs::read_to_string(&skill_md).unwrap_or_default();
            if !skill_body.contains(FIXTURE_SKILL_NAME) {
                bail!(
                    "{:?}: the materialized skill '{}' is missing its name in {}",
                    agent,
                    FIXTURE_SKILL_NAME,
                    skill_md.display()
                );
            }
            let config_toml =
                std::fs::read_to_string(codex_home.join("config.toml")).unwrap_or_default();
            if !config_toml.contains("[mcp_servers.extensions_fixture]") {
                bail!(
                    "{:?}: the Extension MCP server was NOT materialized into the CODEX_HOME Codex \
                     reads (config.toml at {} lacks [mcp_servers.extensions_fixture])",
                    agent,
                    codex_home.display()
                );
            }
            // Codex CONSUMED this home: it seeds its own bundled `.system` skills
            // + a `[projects]` trust entry there, so the materialized artifacts
            // are read by the same Codex process.
            let codex_consumed = codex_home.join("skills").join(".system").exists()
                || config_toml.contains("[projects.");
            info!(
                "EX4b cell {:?}: Tier 2 — Extension skill + MCP config materialized into the isolated \
                 CODEX_HOME Codex reads ({}); codex_consumed_home={}",
                agent,
                codex_home.display(),
                codex_consumed
            );

            // THE model-facing proof for the skill-capable cell: the Extension's
            // skill surfaces in the model's instruction surface of a real
            // proxy-captured request. Newer Codex (`gpt-5.6-sol`) drives a
            // Responses "code mode" turn whose top-level tools are the
            // orchestration meta-tools (`exec`/`wait`/`request_user_input`/
            // `collaboration`) and whose instruction surface is spread across
            // MULTIPLE developer messages — base instructions in the first block,
            // the on-disk **skill catalog** (rendered from `CODEX_HOME/skills/*`)
            // in a later block. Because the skill catalog is loaded synchronously
            // at session init (awaited) and re-rendered every turn, the Extension's
            // skill name + description reach the model DETERMINISTICALLY; the
            // `request_advertises_skill` helper concatenates every
            // developer/system block so the later catalog block is inspected.
            // (The meta-tool tool set is model-forced on this Codex version and
            // is not disableable by a supported flat-single-agent config — see
            // module docs — but that does not affect the instruction surface,
            // which always carries the catalog.)
            let skill_in_system = requests_a.iter().any(|body| {
                ah_agents::extensions_fixture::request_advertises_skill(body, FIXTURE_SKILL_NAME)
            });
            if !skill_in_system {
                let systems: Vec<String> = requests_a
                    .iter()
                    .filter_map(ah_agents::extensions_fixture::extract_system_prompt)
                    .collect();
                bail!(
                    "{:?}: the Extension skill '{}' did NOT surface in any proxy-captured request's \
                     model-facing instruction surface (system/developer blocks). {} request(s) \
                     captured. Instruction surfaces: {:?}",
                    agent,
                    FIXTURE_SKILL_NAME,
                    requests_a.len(),
                    systems
                );
            }
            info!(
                "EX4b cell {:?}: Tier 2 — Extension skill surfaced in the proxy-captured model \
                 instruction surface (skill catalog developer block)",
                agent
            );
        }
        CellSurface::MachineryOnly => {
            info!("EX4b cell {:?}: Tier 1 machinery-only cell", agent);
        }
    }

    // ==================================================================
    // Launch B: `--without figma-wireframing` removes the Extension.
    // ==================================================================
    let ws_b = root.path().join("ws-without");
    let cap_b = root.path().join("cap-without");
    let requests_b = drive_ah_launch(agent, &ah_home, &home_b, &ws_b, &cap_b, true).await?;

    // Tier 1 removal: the effective set resolves empty, so NO provenance for the
    // Extension is recorded under this launch's session home.
    if provenance_lists_extra(&home_b)? {
        bail!(
            "{:?}: --without {EXTRA_NAME} still recorded the Extension in the effective-set provenance",
            agent
        );
    }
    if find_file(&ws_b, ".mcp.json").is_some() || find_file(&ws_b, "SKILL.md").is_some() {
        bail!(
            "{:?}: --without {EXTRA_NAME} still materialized an artifact",
            agent
        );
    }
    // For the MCP cell, also prove removal at the model-facing layer: the tool
    // disappears from the captured requests.
    if matches!(surface, CellSurface::Mcp) && any_request_advertises_tool(&requests_b) {
        bail!(
            "{:?}: --without {EXTRA_NAME} still advertised the fixture MCP tool in the captured \
             requests; the Extension was not removed",
            agent
        );
    }
    info!(
        "EX4b cell {:?}: --without removed the Extension (no provenance / artifacts / tool)",
        agent
    );

    Ok(())
}

/// Assert the matrix is non-vacuous: no cell FAILED, ≥1 cell PASSED, and every
/// skip is an honest not-installed skip.
fn ensure_non_vacuous(results: &MatrixTestResults) -> Result<()> {
    if results.has_failures() {
        bail!("EX4b matrix had failing cells: {:?}", results.failed);
    }
    for (agent, reason) in &results.skipped {
        if !matches!(reason, SkipReason::AgentNotAvailable) {
            bail!(
                "EX4b cell {:?} skipped for a non-availability reason: {}",
                agent,
                reason
            );
        }
    }
    if !results.has_passes() {
        bail!(
            "EX4b matrix ran no real cell (all skipped: {:?}); at least one agent must be \
             installed to prove the Extension becomes live in a real session",
            results.skipped
        );
    }
    Ok(())
}

/// EX4b flagship verification.
///
/// Matrixed across agents. Every cell asserts the Tier-1 launch-machinery
/// guarantees (effective set resolved + provenance, credential injected without
/// tripping fail-closed, secret absent from the repo tree, `--without` removal);
/// the model-facing Tier-2 proof is keyed by the Agent-Capability-Model:
/// - **Claude Code** (mcp Supported → `.mcp.json`): the fixture MCP tool surfaces
///   in `tools`, `.mcp.json` materialized, the injected `FIGMA_API_KEY` reaches
///   the sandbox (observed by the agent-spawned MCP), and `--without` removes the
///   tool from the captured requests.
/// - **Codex** (skills Supported → `.agents/skills`, and the launcher's `$CODEX_HOME/skills`): the Extension's skill + MCP
///   config are materialized into the isolated `CODEX_HOME` Codex reads (the EX4
///   materialization-root fix), Codex consumes that home, and the skill's name +
///   description are HARD-ASSERTED to surface in the model instruction surface of
///   a real proxy-captured request (deterministic — see module docs).
/// - **OpenCode** (facet Unverified): Tier 1 only.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_extra_live_in_real_session_via_llm_proxy() -> Result<()> {
    init_logging();
    info!("Test: e2e_extra_live_in_real_session_via_llm_proxy");

    // The hermetic stdio fixture MCP server, (re)built from this checkout.
    let mcp_bin = workspace_binaries::resolve_or_build_binary("extensions_fixture_mcp")
        .context("build extensions_fixture_mcp")?;
    // Ensure the real `ah` binary is (re)built up front (also gives a clearer
    // error than a per-cell build failure).
    workspace_binaries::resolve_or_build_binary("ah").context("build ah")?;

    let scenario_file = scenarios_dir().join("launcher").join("basic_launcher.yaml");
    assert!(
        scenario_file.exists(),
        "scenario missing: {}",
        scenario_file.display()
    );

    let agents = vec![AgentType::Codex, AgentType::ClaudeCode, AgentType::OpenCode];

    let mcp_bin_c = mcp_bin.clone();
    let results = run_matrix_test(&agents, &scenario_file, move |agent, _path| {
        let mcp_bin = mcp_bin_c.clone();
        async move {
            let surface = match agent {
                AgentType::ClaudeCode => CellSurface::Mcp,
                AgentType::Codex => CellSurface::Skill,
                AgentType::OpenCode => CellSurface::MachineryOnly,
                other => bail!("unexpected agent in EX4b matrix: {other:?}"),
            };
            run_cell(agent, &mcp_bin, surface).await
        }
    })
    .await;

    info!("EX4b matrix results: {}", results.summary());
    ensure_non_vacuous(&results)?;
    Ok(())
}
