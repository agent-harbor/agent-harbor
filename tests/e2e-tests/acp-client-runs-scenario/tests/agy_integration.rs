// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the AntiGravity CLI (`agy`) adapter.
//!
//! 1. **test_agent_capabilities_agy** — AntiGravity's declared capabilities
//! 2. **e2e_agy_rejects_acp_launch** — AH refuses an ACP launch for `agy`
//! 3. **e2e_agy_headless_launch_command_shape** — the `--print` launch AH builds
//!
//! # Test strategy
//!
//! `agy` exposes no ACP transport and no endpoint override (no
//! `--api-base-url`, and the binary carries no `AGY_API_BASE_URL`), so it can
//! be neither driven over stdio ACP nor pointed at a mock provider by
//! environment. These tests therefore assert the launch contract directly and
//! need no `agy` installation. End-to-end traffic coverage runs through the
//! recorder two-hop, which reaches the mock provider via transparent
//! request-capture connect-redirect — see
//! `native_tui_harness::build_agent_command_string`.
//!
//! See `specs/Research/AntiGravity-Session-File-Format.md` for the surface
//! these expectations are derived from.

use acp_client_runs_scenario::agent_types::AgentType;
use ah_agents::AgentExecutor;
use anyhow::Result;
use std::path::PathBuf;
use tempfile::TempDir;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

/// Initialize tracing for tests with environment filter support.
fn init() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

// ============================================================================
// Unit test: test_agent_capabilities_agy
// ============================================================================

/// Verifies AntiGravity AgentCapabilities report the expected feature flags (M7).
#[test]
fn test_agent_capabilities_agy() {
    let caps = AgentType::AntiGravity.capabilities();

    assert!(
        !caps.supports_thinking,
        "AntiGravity should not advertise Anthropic-style thinking blocks"
    );
    assert!(
        !caps.requires_auth,
        "AntiGravity does not require auth (we use API key or skip it)"
    );
    assert!(
        !caps.supports_multimodal,
        "AntiGravity ACP initialize reports image=false"
    );
    assert_eq!(
        caps.preferred_api_style,
        acp_client_runs_scenario::config_gen::ApiStyle::OpenAi
    );
    assert_eq!(
        caps.preferred_api_style,
        AgentType::AntiGravity.preferred_api_style(),
        "capabilities API style should match preferred_api_style()"
    );

    assert_eq!(AgentType::AntiGravity.binary_names(), ["agy"]);
    // `agy` has no ACP subcommand — its subcommand set is
    // {agent, agents, changelog, help, install, models, plugin, plugins,
    // update}. `agy acp` falls through to the interactive TUI and then blocks
    // opening /dev/tty, so AH must not advertise an ACP transport for it.
    assert!(
        AgentType::AntiGravity.acp_args().is_empty(),
        "AntiGravity must expose no ACP arguments"
    );
    assert!(
        !ah_domain_types::AgentSoftware::AntiGravity.supports_acp(),
        "AntiGravity must not claim ACP support"
    );
    assert!(
        !AgentType::AntiGravity.supports_acp(),
        "the harness capability must match the production registry"
    );
    assert_eq!(AgentType::AntiGravity.proxy_agent_type(), "agy");
    assert!(AgentType::AntiGravity.requires_proxy());
    assert!(!AgentType::AntiGravity.requires_scenario_arg());
    assert!(AgentType::AntiGravity.supports_native_tui());
}

// ============================================================================
// E2E: e2e_agy_acp_handshake
// ============================================================================

/// Verifies AH refuses an ACP launch for AntiGravity with an explanatory error.
///
/// `agy` exposes no ACP transport. An earlier revision of this integration
/// spawned `agy acp`, which silently falls through to the interactive TUI and
/// then blocks trying to open a TTY. The adapter must fail fast instead.
#[tokio::test]
async fn e2e_agy_rejects_acp_launch() -> Result<()> {
    init();

    let temp = tempfile::tempdir()?;
    let agent: ah_agents::antigravity::AntiGravityAgent =
        ah_agents::antigravity::AntiGravityAgent::new();
    let config = ah_agents::AgentLaunchConfig::new(temp.path())
        .prompt("hello")
        .acp_binary(PathBuf::from("agy"));

    let error = agent
        .prepare_launch(config)
        .await
        .expect_err("an ACP launch for agy must be refused, not attempted");
    assert!(
        error.to_string().contains("does not implement ACP"),
        "expected an explicit no-ACP error, got: {error}"
    );

    Ok(())
}

/// Verifies the headless launch `agy` actually supports.
///
/// `agy` has no ACP transport and no endpoint override, so it cannot be driven
/// over a stdio ACP connection nor pointed at the mock provider by environment.
/// This asserts the command AH builds for the supported headless path; the
/// end-to-end traffic assertion lives on the recorder two-hop, which reaches
/// the mock provider through transparent request-capture connect-redirect
/// (see `native_tui_harness::build_agent_command_string`).
#[tokio::test]
async fn e2e_agy_headless_launch_command_shape() -> Result<()> {
    init();

    let temp_dir = TempDir::new()?;
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;

    let agent = ah_agents::antigravity::AntiGravityAgent::new();
    let config = ah_agents::AgentLaunchConfig::new(temp_dir.path())
        .working_dir(&workspace)
        .prompt("write a greeting file")
        .model("gemini-3.6-flash-medium".to_string())
        .interactive(false);

    let cmd = agent.prepare_launch(config).await?;
    let std_cmd = cmd.as_std();

    let args: Vec<String> = std_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(
        args.contains(&"--print".to_string()),
        "headless launch must use agy's real --print flag, got {args:?}"
    );
    assert!(
        args.contains(&"--dangerously-skip-permissions".to_string()),
        "headless launch must auto-approve tool permissions, got {args:?}"
    );
    assert!(
        !args.iter().any(|a| a == "acp"),
        "agy has no acp subcommand, got {args:?}"
    );

    let envs: std::collections::HashMap<String, Option<String>> = std_cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|s| s.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert_eq!(
        envs.get("GEMINI_DIR").cloned().flatten(),
        Some(temp_dir.path().join(".gemini").to_string_lossy().into_owned()),
        "GEMINI_DIR is the only state-relocation knob agy honours"
    );

    Ok(())
}
