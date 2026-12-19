// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX6b — the Extensions Marketplace publish→install→real-session roundtrip e2e for
//! milestone `EX6: Extensions Marketplace`.
//!
//! This is the marketplace-layer companion to the EX5b add-from-file e2e
//! (`extensions_cli_add_from_file.rs`) and the EX4b flagship
//! (`extensions_live_launch.rs`). It proves that installing a signed Extension FROM A
//! MARKETPLACE shares the SAME integration-tested add-from-file → live-session
//! path those two exercise — i.e. the Marketplace adds NO separate
//! download-and-apply code, only a fetch→verify front-half in front of the EX0
//! add-from-file primitive.
//!
//! Where EX5b drives `ah extensions add <name> --from <dir>` to land the Extension, this
//! e2e drives the REAL Marketplace CLI end-to-end, per cell:
//!
//! 1. **Publish.** `ah extensions publish <src_dir> --marketplace <registry_dir>
//!    --as <requester>` signs + versions + content-addresses the Extension and
//!    writes it into a hermetic local registry `TempDir`. The workspace has no
//!    `.ah/org/`, so the requester resolves to the spec's solo-developer context
//!    (implicitly holds `publication.approve`) and the outward publish is
//!    authorized. Asserted: the signed, versioned artifact landed at
//!    `<registry>/<name>/<version>/{extra.toml, skills/…, extra.sig,
//!    publisher.toml}` plus the registry-root `publishers.toml` trust anchor.
//! 2. **Install.** `ah extensions install <name> --marketplace <registry_dir>`
//!    fetches the artifact into a temp dir, VERIFIES its ed25519 signature
//!    against the registry trust anchor (recomputing the content hash from the
//!    artifact bytes), and reduces to the add-from-file primitive — landing the
//!    store tree at `$AH_HOME/extensions/<name>/` and appending `<name>` to the
//!    user-scope `[extensions] default`. Asserted: the CLI (NOT a direct `--from`)
//!    wrote the store tree AND the config, proving fetch+verify+add-from-file.
//! 3. **Launch.** `ah <agent> --non-interactive --llm-api <proxy>` launches the
//!    real agent end-to-end over the installed Extension; the production
//!    resolve→materialize→inject runs, and the assertions mirror EX4b/EX5b's two
//!    tiers, keyed by the target's Agent-Capability-Model facet.
//!
//! **Tier 1 — launch-machinery guarantees (every cell, capture-independent).**
//! The real `ah <agent>` launch of the installed credential-bearing Extension:
//! - succeeds (fail-closed injection did NOT trip — the vault secret resolved);
//! - records **effective-set provenance** (`effective-set.json`) listing the
//!   Extension + its `env:FIGMA_API_KEY` credential scope, with **no secret**;
//! - leaves the credential **absent from the repo tree**; and
//! - a second `ah <agent> --without <name>` launch **removes** the Extension.
//!
//! **Tier 2 — the load-bearing model-facing proof.**
//! - **Claude Code (MCP)** — the proxy-captured LLM request advertises the
//!   fixture MCP tool (`extensions_fixture_probe`) in `tools`, `.mcp.json` is
//!   materialized, and the injected `FIGMA_API_KEY` is observed by the
//!   agent-spawned fixture MCP server. `--without` then makes the tool
//!   disappear from the captured requests.
//! - **Codex (skills + MCP)** — the Extension's skill + MCP config materialize into
//!   the isolated `CODEX_HOME` Codex reads, and the skill's name + description
//!   surface in the model instruction surface of a real proxy-captured request.
//! - **OpenCode (Unverified facet)** — Tier 1 only (honest absence).
//!
//! The matrix self-gates on agent availability the standard way (a not-installed
//! agent is skipped, never a hard failure) but requires ≥1 real cell to run and
//! assert (`ensure_non_vacuous`), so the proof is never vacuous.
//!
//! See `extensions_cli_add_from_file.rs` and `extensions_live_launch.rs` for the full
//! rationale of the per-agent capability keying, the Codex materialization-root
//! fix, and why Codex's meta-tool tool set is model-forced while its skill
//! catalog surfaces deterministically in the instruction surface.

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
const FIXTURE_SKILL_NAME: &str = "extras-fixture-skill-ex6b";

/// The Extension's name (its registry key, store directory + the `[extensions] default`
/// reference).
const EXTRA_NAME: &str = "figma-wireframing";

/// The Extension's published version (matches the source manifest below).
const EXTRA_VERSION: &str = "1.0.0";

/// The publisher id / requester who signs + publishes the artifact. With no
/// `.ah/org/` in the workspace the requester is the solo-developer context and
/// is authorized for the outward publish.
const PUBLISHER_ID: &str = "ex6b-marketplace-publisher";

/// The sealed figma-pat secret. Distinctive so a repo-tree grep is meaningful.
const FIGMA_SECRET: &str = "figd_EX6B-REAL-figma-secret-do-not-leak-9a3f1e70";

/// The passphrase that unlocks the test vault (delivered to `ah` via
/// `AH_VAULT_PASSPHRASE`).
const VAULT_PASSPHRASE: &str = "ex6b-marketplace-roundtrip-vault-passphrase";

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
        other => panic!("unmapped agent type in EX6b matrix: {other:?}"),
    }
}

/// The `ah <launcher>` subcommand name for this agent.
fn launcher_subcommand(agent: AgentType) -> &'static str {
    match agent {
        AgentType::Codex => "codex",
        AgentType::ClaudeCode => "claude",
        AgentType::OpenCode => "opencode",
        other => panic!("unmapped agent type in EX6b matrix: {other:?}"),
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
/// every cell asserts). See the module docs (and `extensions_live_launch.rs`) for
/// why Tier 2 is capability-keyed.
#[derive(Debug, Clone, Copy)]
enum CellSurface {
    /// MCP-capable cell (Claude Code): the fixture MCP tool surfaces in the
    /// captured `tools`, `.mcp.json` is materialized, the injected
    /// `FIGMA_API_KEY` is observed by the agent-spawned MCP server, and
    /// `--without` removes the tool from requests.
    Mcp,
    /// Skill-capable cell (Codex): the Extension's skill + MCP config materialize
    /// into the isolated `CODEX_HOME` Codex reads, Codex consumes that home, and
    /// the skill surfaces (name + description) in the model instruction surface
    /// of a real proxy-captured request.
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

/// Write the figma-wireframing-style Extension SOURCE tree under `<parent>/<name>/`
/// (a directory OUTSIDE the store AND outside the registry — `ah extensions publish`
/// copies it into the registry, and `ah extensions install` later fetches it back).
/// Returns the source directory to pass to `publish`. The layout matches the
/// flagship's on-disk store tree: an `extra.toml` (skill + hermetic stdio
/// fixture MCP + `figma-pat` env credential) plus the skill payload. The MCP
/// server carries `AH_EXTRAS_FIXTURE_ENV_DUMP=<dump_path>` so the fixture MCP,
/// spawned by an MCP-capable agent, records the injected `FIGMA_API_KEY`.
fn write_extra_source(parent: &Path, mcp_bin: &Path, dump_path: &Path) -> Result<PathBuf> {
    let dir = parent.join(EXTRA_NAME);
    let skills_dir = dir.join("skills");
    std::fs::create_dir_all(&skills_dir).context("create extra skills dir")?;

    let extra_toml = format!(
        r#"name = "{EXTRA_NAME}"
version = "{EXTRA_VERSION}"
description = "Hermetic figma-wireframing-style Extension for the EX6b Marketplace roundtrip e2e."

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
        "---\nname: {FIXTURE_SKILL_NAME}\ndescription: Hermetic EX6b figma-wireframing probe skill \
         surfaced to the model to prove Marketplace-installed Extensions injection at launch.\n---\n\n# \
         Figma wireframing fixture skill\n\nWhen asked to run the hermetic probe, call the \
         `{FIXTURE_MCP_TOOL_NAME}` tool.\n"
    );
    std::fs::write(skills_dir.join(format!("{EXTRA_NAME}.md")), skill_md).context("write skill")?;
    Ok(dir)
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

/// Read the `[extensions] default` list from the user config at
/// `$AH_HOME/config.toml`.
fn read_user_default(ah_home: &Path) -> Vec<String> {
    let path = ah_home.join("config.toml");
    if !path.exists() {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(doc) = text.parse::<toml::Value>() else {
        return Vec::new();
    };
    doc.get("extensions")
        .and_then(|e| e.get("default"))
        .and_then(|d| d.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Drive the REAL `ah extensions publish <src_dir> --marketplace <registry_dir>
/// --as <PUBLISHER_ID>` binary (same binary-resolution + env as the launch),
/// signing + versioning + content-addressing the Extension into the hermetic local
/// registry. The subprocess cwd is a directory with NO `.ah/org/`, so the
/// requester resolves to the spec's solo-developer context (holds
/// `publication.approve`) and the outward publish is authorized.
async fn drive_ah_extras_publish(
    ah_bin: &Path,
    ah_home: &Path,
    fake_home: &Path,
    src_dir: &Path,
    registry_dir: &Path,
    cwd: &Path,
) -> Result<()> {
    let mut cmd = TokioCommand::new(ah_bin);
    cmd.arg("extensions")
        .arg("publish")
        .arg(src_dir)
        .arg("--marketplace")
        .arg(registry_dir)
        .arg("--as")
        .arg(PUBLISHER_ID)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .env("AH_HOME", ah_home)
        .env("_AH_TEST_HOME", fake_home)
        .env("HOME", fake_home)
        .env("USERPROFILE", fake_home)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(Duration::from_secs(60), cmd.output()).await {
        Ok(result) => result.context("run `ah extensions publish`")?,
        Err(_) => bail!("`ah extensions publish` timed out after 60s"),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if !output.status.success() {
        bail!(
            "`ah extensions publish {} --marketplace {}` failed with {:?}\n--- stdout ---\n{}\n--- \
             stderr ---\n{}",
            src_dir.display(),
            registry_dir.display(),
            output.status.code(),
            stdout,
            stderr
        );
    }
    info!("EX6b `ah extensions publish` OK: {}", stdout.trim());
    Ok(())
}

/// Drive the REAL `ah extensions install <EXTRA_NAME> --marketplace <registry_dir>`
/// binary against the isolated `AH_HOME` (same binary-resolution + env as the
/// launch). This is the deliverable under test: fetch → verify signature →
/// add-from-file, landing the store tree AND appending to `[extensions] default`.
async fn drive_ah_extras_install(
    ah_bin: &Path,
    ah_home: &Path,
    fake_home: &Path,
    registry_dir: &Path,
) -> Result<()> {
    let mut cmd = TokioCommand::new(ah_bin);
    cmd.arg("extensions")
        .arg("install")
        .arg(EXTRA_NAME)
        .arg("--marketplace")
        .arg(registry_dir)
        .env("NO_COLOR", "1")
        .env("AH_HOME", ah_home)
        .env("_AH_TEST_HOME", fake_home)
        .env("HOME", fake_home)
        .env("USERPROFILE", fake_home)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(Duration::from_secs(60), cmd.output()).await {
        Ok(result) => result.context("run `ah extensions install`")?,
        Err(_) => bail!("`ah extensions install` timed out after 60s"),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if !output.status.success() {
        bail!(
            "`ah extensions install {EXTRA_NAME} --marketplace {}` failed with {:?}\n--- stdout ---\n{}\
             \n--- stderr ---\n{}",
            registry_dir.display(),
            output.status.code(),
            stdout,
            stderr
        );
    }
    info!("EX6b `ah extensions install` OK: {}", stdout.trim());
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
    ah_bin: &Path,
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

    let url = llm_api_url(agent, port);

    let mut cmd = TokioCommand::new(ah_bin);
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
        .arg("ex6b-test-key")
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
        "EX6b {:?} launch (without={without}) exit={:?}",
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

/// Assert the signed, versioned artifact the publish CLI wrote into the registry
/// is present in full: the manifest, the skill payload, the detached signature,
/// the publisher sidecar, and the registry-root trust anchor.
fn assert_published_artifact(agent: AgentType, registry_dir: &Path) -> Result<()> {
    let artifact_dir = registry_dir.join(EXTRA_NAME).join(EXTRA_VERSION);
    let expect = |rel: &str| -> Result<()> {
        let p = artifact_dir.join(rel);
        if !p.is_file() {
            bail!(
                "{:?}: `ah extensions publish` did not write '{rel}' in the signed artifact (expected \
                 {})",
                agent,
                p.display()
            );
        }
        Ok(())
    };
    expect("extra.toml")?;
    expect(&format!("skills/{EXTRA_NAME}.md"))?;
    expect("extra.sig")?;
    expect("publisher.toml")?;

    // The registry-root trust anchor establishing the publisher key.
    let publishers = registry_dir.join("publishers.toml");
    if !publishers.is_file() {
        bail!(
            "{:?}: `ah extensions publish` did not establish the registry trust anchor (expected {})",
            agent,
            publishers.display()
        );
    }
    let anchor = std::fs::read_to_string(&publishers).context("read publishers.toml")?;
    if !anchor.contains(PUBLISHER_ID) {
        bail!(
            "{:?}: the registry trust anchor does not record the publisher id '{PUBLISHER_ID}': \
             {anchor}",
            agent
        );
    }
    // The signature must be non-empty hex (the artifact was actually signed).
    let sig = std::fs::read_to_string(artifact_dir.join("extra.sig")).context("read extra.sig")?;
    if sig.trim().len() != 128 {
        bail!(
            "{:?}: the artifact signature is not a 64-byte ed25519 signature (128 hex chars); got \
             {} chars",
            agent,
            sig.trim().len()
        );
    }
    info!(
        "EX6b cell {:?}: signed artifact published at {} (+publishers.toml trust anchor)",
        agent,
        artifact_dir.display()
    );
    Ok(())
}

/// Run one matrix cell: publish the figma-wireframing Extension into a hermetic
/// local Marketplace registry, install it via the REAL `ah extensions install
/// --marketplace` CLI (fetch → verify → add-from-file), then a real `ah <agent>`
/// launch of it through the proxy. Every cell asserts the published artifact,
/// the install's add-from-file effect (store tree + config append), and the
/// Tier-1 launch-machinery guarantees; the MCP/skill-capable cells additionally
/// assert the Tier-2 model-facing proof (see module docs).
async fn run_cell(
    agent: AgentType,
    ah_bin: &Path,
    mcp_bin: &Path,
    surface: CellSurface,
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
        "EX6b cell {:?}: facet skills={:?} mcp={:?} (verified {}); surface={:?}",
        agent, skills_facet, mcp_facet, caps.verified_version, surface
    );

    let root = TempDir::new().context("cell root")?;
    let ah_home = root.path().join("ah-home");
    let home_a = root.path().join("home-active");
    let home_b = root.path().join("home-without");
    let source_root = root.path().join("extra-source");
    let registry_dir = root.path().join("marketplace-registry");
    let publish_cwd = root.path().join("publish-cwd");
    let dump_path = root.path().join("figma-env-dump.txt");
    std::fs::create_dir_all(&ah_home).context("create ah home")?;
    std::fs::create_dir_all(&home_a).context("create active home")?;
    std::fs::create_dir_all(&home_b).context("create without home")?;
    std::fs::create_dir_all(&source_root).context("create extra source root")?;
    std::fs::create_dir_all(&registry_dir).context("create registry dir")?;
    // A cwd with NO `.ah/org/`, so the publish resolves to the solo-developer
    // org context (implicitly authorized for `publication.approve`).
    std::fs::create_dir_all(&publish_cwd).context("create publish cwd")?;

    // --- Build the Extension SOURCE dir OUTSIDE the store and the registry ---
    let src_dir = write_extra_source(&source_root, mcp_bin, &dump_path)?;

    // ==================================================================
    // THE DELIVERABLE UNDER TEST, STEP 1: publish the signed artifact.
    // ==================================================================
    drive_ah_extras_publish(
        ah_bin,
        &ah_home,
        root.path(),
        &src_dir,
        &registry_dir,
        &publish_cwd,
    )
    .await?;
    assert_published_artifact(agent, &registry_dir)?;

    // ==================================================================
    // THE DELIVERABLE UNDER TEST, STEP 2: install fetches + VERIFIES the
    // signature + reduces to add-from-file. We drive the REAL
    // `ah extensions install --marketplace` CLI (NOT a direct `--from`), so a
    // populated store tree + config prove fetch+verify+add-from-file.
    // ==================================================================
    drive_ah_extras_install(ah_bin, &ah_home, root.path(), &registry_dir).await?;

    // Assert the install landed the store tree at the canonical
    // $AH_HOME/extensions/<name>/ (`extras/` is the legacy read fallback).
    let stored = ah_home.join("extensions").join(EXTRA_NAME);
    if !stored.join("extra.toml").is_file() {
        bail!(
            "{:?}: `ah extensions install --marketplace` did not land the store tree; expected {}",
            agent,
            stored.join("extra.toml").display()
        );
    }
    if !stored.join("skills").join(format!("{EXTRA_NAME}.md")).is_file() {
        bail!(
            "{:?}: `ah extensions install --marketplace` did not stage the verified skill payload into \
             the store (expected {})",
            agent,
            stored.join("skills").join(format!("{EXTRA_NAME}.md")).display()
        );
    }
    // Assert the install appended <name> to the user-scope `[extensions] default`.
    let default = read_user_default(&ah_home);
    if !default.iter().any(|n| n == EXTRA_NAME) {
        bail!(
            "{:?}: `ah extensions install --marketplace` did not append '{EXTRA_NAME}' to the user \
             [extensions] default set (got {default:?})",
            agent
        );
    }
    info!(
        "EX6b cell {:?}: `ah extensions install --marketplace` fetched+verified+landed the store tree \
         + appended to [extensions] default ({default:?})",
        agent
    );

    // --- Seal the figma-pat into the test vault ---
    seal_vault(&ah_home)?;

    // ==================================================================
    // Launch A: the installed user-default Extension is active.
    // ==================================================================
    let ws_a = root.path().join("ws-active");
    let cap_a = root.path().join("cap-active");
    // A successful return means the launch exited 0 — i.e. fail-closed
    // credential injection did NOT trip, so the vault secret resolved and was
    // injected into the agent's child env. (Tier 1: launch + injection.)
    let requests_a =
        drive_ah_launch(ah_bin, agent, &ah_home, &home_a, &ws_a, &cap_a, false).await?;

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
            "{:?}: provenance does not list the Marketplace-installed Extension '{EXTRA_NAME}': \
             {prov_text}",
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
        "EX6b cell {:?}: Tier 1 effective-set provenance OK ({})",
        agent,
        prov_path.display()
    );

    // Tier 1 — (b) the credential secret is ABSENT from the repo working copy.
    if tree_contains_secret(&ws_a, FIGMA_SECRET) {
        bail!(
            "{:?}: the figma-pat secret leaked into the repo tree at {}",
            agent,
            ws_a.display()
        );
    }
    info!(
        "EX6b cell {:?}: Tier 1 secret absent from the repo tree",
        agent
    );

    // --- Tier 2 / per-surface assertions on the active launch ---
    let tool_present = any_request_advertises_tool(&requests_a);
    let observed_tools: Vec<String> = requests_a.iter().flat_map(advertised_tool_names).collect();
    info!(
        "EX6b cell {:?}: {} captured request(s); tool_present={}; tools={:?}",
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
                "EX6b cell {:?}: Tier 2 — MCP tool surfaced + figma-pat injected + visible to the \
                 agent sandbox",
                agent
            );
        }
        CellSurface::Skill => {
            // The Extension's skill AND MCP config are materialized into the isolated
            // `CODEX_HOME` Codex actually reads for a host-home custom-API launch
            // (the EX4 materialization-root fix); see `extensions_live_launch.rs`.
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
            let codex_consumed = codex_home.join("skills").join(".system").exists()
                || config_toml.contains("[projects.");
            info!(
                "EX6b cell {:?}: Tier 2 — Extension skill + MCP config materialized into the isolated \
                 CODEX_HOME Codex reads ({}); codex_consumed_home={}",
                agent,
                codex_home.display(),
                codex_consumed
            );

            // THE model-facing proof for the skill-capable cell: the Extension's
            // skill surfaces in the model instruction surface of a real
            // proxy-captured request (the on-disk skill catalog, rendered into a
            // developer block — loaded synchronously at session init, so
            // deterministic; see `extensions_live_launch.rs`).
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
                "EX6b cell {:?}: Tier 2 — Extension skill surfaced in the proxy-captured model \
                 instruction surface (skill catalog developer block)",
                agent
            );
        }
        CellSurface::MachineryOnly => {
            info!("EX6b cell {:?}: Tier 1 machinery-only cell", agent);
        }
    }

    // ==================================================================
    // Launch B: `--without figma-wireframing` removes the Extension.
    // ==================================================================
    let ws_b = root.path().join("ws-without");
    let cap_b = root.path().join("cap-without");
    let requests_b = drive_ah_launch(ah_bin, agent, &ah_home, &home_b, &ws_b, &cap_b, true).await?;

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
        "EX6b cell {:?}: --without removed the Extension (no provenance / artifacts / tool)",
        agent
    );

    Ok(())
}

/// Assert the matrix is non-vacuous: no cell FAILED, ≥1 cell PASSED, and every
/// skip is an honest not-installed skip.
fn ensure_non_vacuous(results: &MatrixTestResults) -> Result<()> {
    if results.has_failures() {
        bail!("EX6b matrix had failing cells: {:?}", results.failed);
    }
    for (agent, reason) in &results.skipped {
        if !matches!(reason, SkipReason::AgentNotAvailable) {
            bail!(
                "EX6b cell {:?} skipped for a non-availability reason: {}",
                agent,
                reason
            );
        }
    }
    if !results.has_passes() {
        bail!(
            "EX6b matrix ran no real cell (all skipped: {:?}); at least one agent must be \
             installed to prove the Marketplace-installed Extension becomes live in a real session",
            results.skipped
        );
    }
    Ok(())
}

/// EX6b verification.
///
/// Matrixed across agents. Every cell first publishes a signed, versioned Extension
/// into a hermetic local Marketplace registry via the REAL `ah extensions publish
/// --marketplace` CLI (asserting the signed artifact landed), then installs it
/// via the REAL `ah extensions install --marketplace` CLI (fetch → verify signature
/// → add-from-file, asserting it lands the store tree AND appends to `[extensions]
/// default`), then asserts the same launch-machinery + model-facing guarantees
/// as the EX4b flagship over the installed Extension — proving the Marketplace
/// install shares the integration-tested add-from-file → live-session path.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_marketplace_install_roundtrip_via_proxy() -> Result<()> {
    init_logging();
    info!("Test: e2e_marketplace_install_roundtrip_via_proxy");

    // The hermetic stdio fixture MCP server, (re)built from this checkout.
    let mcp_bin = workspace_binaries::resolve_or_build_binary("extensions_fixture_mcp")
        .context("build extensions_fixture_mcp")?;
    // The real `ah` binary, resolved/built up front (shared by every cell for
    // `ah extensions publish`, `ah extensions install`, and `ah <agent>`).
    let ah_bin = workspace_binaries::resolve_or_build_binary("ah").context("build ah")?;

    let scenario_file = scenarios_dir().join("launcher").join("basic_launcher.yaml");
    assert!(
        scenario_file.exists(),
        "scenario missing: {}",
        scenario_file.display()
    );

    let agents = vec![AgentType::Codex, AgentType::ClaudeCode, AgentType::OpenCode];

    let mcp_bin_c = mcp_bin.clone();
    let ah_bin_c = ah_bin.clone();
    let results = run_matrix_test(&agents, &scenario_file, move |agent, _path| {
        let mcp_bin = mcp_bin_c.clone();
        let ah_bin = ah_bin_c.clone();
        async move {
            let surface = match agent {
                AgentType::ClaudeCode => CellSurface::Mcp,
                AgentType::Codex => CellSurface::Skill,
                AgentType::OpenCode => CellSurface::MachineryOnly,
                other => bail!("unexpected agent in EX6b matrix: {other:?}"),
            };
            run_cell(agent, &ah_bin, &mcp_bin, surface).await
        }
    })
    .await;

    info!("EX6b matrix results: {}", results.summary());
    ensure_non_vacuous(&results)?;
    Ok(())
}
