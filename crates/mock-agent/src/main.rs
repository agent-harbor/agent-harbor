// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal ACP-mode entrypoint for mock-agent

use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol::AgentSideConnection;
use ah_logging::{self, CliLogLevel, Level, LogFormat};
use ah_scenario_format::{
    AcpCapabilities, AcpMcpCapabilities, AcpPromptCapabilities, Scenario, ScenarioLoader,
    ScenarioSource,
};
use anyhow::Context;
use clap::Parser;
use mock_agent::executor::ScenarioAgent;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

#[derive(Debug, Parser)]
struct Args {
    /// Scenario file or directory
    #[arg(short, long)]
    scenario: Vec<PathBuf>,

    /// Select scenario by name
    #[arg(long)]
    scenario_name: Option<String>,

    /// Select scenario by sessionId (from sessionStart)
    #[arg(long)]
    session_id: Option<String>,

    /// Select scenario by matching initial prompt (Levenshtein best match)
    #[arg(long)]
    match_prompt: Option<String>,

    /// Working directory to advertise/override (passed through new_session)
    #[arg(long)]
    cwd: Option<PathBuf>,

    /// MCP servers JSON array to advertise (overrides scenario acp.mcpServers)
    #[arg(long)]
    mcp_servers: Option<String>,

    /// Protocol version
    #[arg(long, default_value = "1")]
    protocol_version: u32,

    /// Override capability: loadSession
    #[arg(long)]
    load_session: Option<bool>,
    /// Override capability: prompt image support
    #[arg(long)]
    image_support: Option<bool>,
    /// Override capability: prompt audio support
    #[arg(long)]
    audio_support: Option<bool>,
    /// Override capability: prompt embedded context support
    #[arg(long)]
    embedded_context: Option<bool>,
    /// Override capability: MCP HTTP transport support
    #[arg(long)]
    mcp_http: Option<bool>,
    /// Override capability: MCP SSE transport support
    #[arg(long)]
    mcp_sse: Option<bool>,
    /// Disable wrapping runCmd tool calls in `ah show-sandbox-execution` follower commands.
    /// When set, runCmd will execute the raw command under `sh -c`, closer to a standard ACP agent.
    #[arg(long)]
    disable_follower: bool,

    /// Role filter for multi-role scenarios. Only timeline events tagged with
    /// this role (or untagged global events) will be played back.
    /// Falls back to `AH_SCENARIO_ROLE` environment variable if not specified.
    #[arg(long)]
    role: Option<String>,

    /// Grace period in milliseconds before exiting after IO completes.
    /// This allows terminal streaming tasks to complete. Set to 0 for immediate exit.
    /// Default: 10000 (10 seconds)
    #[arg(long, default_value = "10000")]
    grace_period_ms: u64,

    /// How long a turn waits, in milliseconds, for its pending terminal
    /// commands before it ends anyway. Default: 10000 (10 seconds).
    #[arg(long)]
    terminal_wait_ms: Option<u64>,

    /// Optional log file (defaults to standard component log path).
    #[arg(long)]
    log_file: Option<PathBuf>,

    /// Log level (default: info)
    #[arg(long, value_enum)]
    log_level: Option<CliLogLevel>,

    /// Log format (default: plaintext)
    #[arg(long, value_enum)]
    log_format: Option<LogFormat>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _logging_guard = init_logging(&args)?;

    if args.scenario.is_empty() {
        anyhow::bail!("--scenario is required");
    }

    // Best-effort parse MCP servers upfront to fail fast on bad JSON.
    let parsed_mcp_servers: Option<serde_json::Value> = if let Some(raw) = &args.mcp_servers {
        Some(
            serde_json::from_str(raw).context(
                "--mcp-servers must be valid JSON array (e.g. [{\"name\":\"fs\",\"command\":\"mcp-server-filesystem\"}])",
            )?,
        )
    } else {
        None
    };

    let sources: Vec<_> = args
        .scenario
        .iter()
        .map(|p| {
            if p.is_dir() {
                ScenarioSource::Directory(p.clone())
            } else {
                ScenarioSource::File(p.clone())
            }
        })
        .collect();

    let loader = ScenarioLoader::from_sources(sources)?;
    let scenario = select_scenario(&loader, &args)?;
    enforce_loadsession_capability(&scenario)?;
    let cap_override = build_capability_override(&args);

    // Resolve role: CLI flag takes precedence, then env var.
    let role = args.role.clone().or_else(|| std::env::var("AH_SCENARIO_ROLE").ok());

    if let Some(ref r) = role {
        tracing::info!(role = %r, "Using role filter for scenario playback");
    }

    // Use multi-session capable agent for proper concurrent session support
    // This allows the access point to share a single agent process across multiple sessions
    let agent = ScenarioAgent::new_multi_session_with_role(
        scenario.clone(),
        cap_override,
        args.cwd.clone(),
        parsed_mcp_servers,
        !args.disable_follower,
        role,
    );
    let agent = match args.terminal_wait_ms {
        Some(millis) => agent.with_terminal_wait(std::time::Duration::from_millis(millis)),
        None => agent,
    };

    let grace_period_ms = args.grace_period_ms;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let stdout = tokio::io::stdout();
            let stdin = tokio::io::stdin();
            let (agent_conn, agent_io) = AgentSideConnection::new(
                agent.clone(),
                stdout.compat_write(),
                stdin.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );
            let agent_conn = Arc::new(agent_conn);
            agent.attach_client_connection(agent_conn.clone()).await;

            // Run the agent IO loop. The result doesn't affect the grace period.
            let io_result = agent_io.await;
            if let Err(e) = &io_result {
                tracing::warn!(?e, "Agent IO returned with error");
            }

            // Give spawned terminal streaming tasks a chance to complete.
            // Without this delay, tasks spawned via spawn_local may be cancelled
            // when the LocalSet exits immediately after agent_io completes.
            // This grace period allows terminal output to be captured and sent.
            if grace_period_ms > 0 {
                tracing::info!(
                    grace_period_ms,
                    "Agent IO completed, giving spawned tasks time to complete..."
                );
                let iterations = (grace_period_ms / 100).max(1);
                for i in 0..iterations {
                    // Yield to allow spawned tasks to run
                    tokio::task::yield_now().await;
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    if i % 10 == 0 && i > 0 {
                        tracing::debug!("Grace period: {} seconds elapsed", i / 10);
                    }
                }
                tracing::info!(grace_period_ms, "Grace period complete, exiting");
            } else {
                tracing::info!("Agent IO completed, no grace period, exiting immediately");
            }

            io_result
        })
        .await?;

    Ok(())
}

fn init_logging(args: &Args) -> anyhow::Result<ah_logging::LoggingGuard> {
    let level: Level = args.log_level.unwrap_or(CliLogLevel::Info).into();
    let format = args.log_format.unwrap_or(LogFormat::Plaintext);
    if let Some(path) = &args.log_file {
        ah_logging::init_to_file("mock-agent", level, format, path, None)
    } else if let Some(path) = std::env::var_os(ah_logging::AH_LOG_FILE_ENV) {
        // Honour `AH_LOG_FILE` like every `ah` component does: the test suite
        // exports it so a spawned mock agent does not create or append to the
        // developer's real `%APPDATA%\agent-harbor\agent-harbor.log`, which is
        // what `init_to_standard_file` alone would open.
        ah_logging::init_to_file(
            "mock-agent",
            level,
            format,
            std::path::Path::new(&path),
            None,
        )
    } else {
        ah_logging::init_to_standard_file("mock-agent", level, format)
    }
}

fn select_scenario(loader: &ScenarioLoader, args: &Args) -> anyhow::Result<Arc<Scenario>> {
    if loader.scenarios().is_empty() {
        anyhow::bail!("no scenarios found");
    }

    if let Some(name) = &args.scenario_name {
        if let Some(rec) = loader.scenarios().iter().find(|r| r.scenario.name == *name) {
            return Ok(Arc::new(rec.scenario.clone()));
        }
        anyhow::bail!("no scenario matching name {}", name);
    }

    if let Some(sess) = &args.session_id {
        let mut matches: Vec<&ah_scenario_format::ScenarioRecord> = loader
            .scenarios()
            .iter()
            .filter(|r| {
                r.scenario
                    .partition_by_session_start()
                    .session_start
                    .as_ref()
                    .and_then(|s| s.session_id.as_ref())
                    .map(|id| id == sess)
                    .unwrap_or(false)
            })
            .collect();
        if matches.is_empty() {
            anyhow::bail!("no scenario with sessionStart.sessionId matching {}", sess);
        }
        matches.sort_by_key(|r| r.scenario.name.clone());
        return Ok(Arc::new(matches[0].scenario.clone()));
    }

    if let Some(prompt) = &args.match_prompt {
        if let Some((rec, dist)) = best_prompt_match(loader, prompt) {
            // Simple threshold: require some similarity to avoid wild picks.
            if dist > 64 {
                anyhow::bail!("no scenario prompt is similar enough to '{}'", prompt);
            }
            return Ok(Arc::new(rec.scenario.clone()));
        }
    }

    Ok(Arc::new(loader.scenarios()[0].scenario.clone()))
}

fn enforce_loadsession_capability(scenario: &Scenario) -> anyhow::Result<()> {
    let has_session_start = scenario.partition_by_session_start().session_start.is_some();
    if has_session_start {
        let load_cap = scenario
            .acp
            .as_ref()
            .and_then(|a| a.capabilities.as_ref())
            .and_then(|c| c.load_session)
            .unwrap_or(false);
        if !load_cap {
            anyhow::bail!(
                "scenario '{}' includes sessionStart but acp.capabilities.loadSession is false/absent",
                scenario.name
            );
        }
    }
    Ok(())
}

fn build_capability_override(args: &Args) -> Option<AcpCapabilities> {
    let mut caps = AcpCapabilities {
        load_session: args.load_session,
        prompt_capabilities: None,
        mcp_capabilities: None,
    };

    if args.image_support.is_some()
        || args.audio_support.is_some()
        || args.embedded_context.is_some()
    {
        caps.prompt_capabilities = Some(AcpPromptCapabilities {
            image: args.image_support,
            audio: args.audio_support,
            embedded_context: args.embedded_context,
        });
    }

    if args.mcp_http.is_some() || args.mcp_sse.is_some() {
        caps.mcp_capabilities = Some(AcpMcpCapabilities {
            http: args.mcp_http,
            sse: args.mcp_sse,
        });
    }

    if caps.load_session.is_some()
        || caps.prompt_capabilities.is_some()
        || caps.mcp_capabilities.is_some()
    {
        Some(caps)
    } else {
        None
    }
}

fn best_prompt_match<'a>(
    loader: &'a ScenarioLoader,
    prompt: &str,
) -> Option<(&'a ah_scenario_format::ScenarioRecord, usize)> {
    let mut best: Option<(&ah_scenario_format::ScenarioRecord, usize)> = None;
    // Prefer scenarios tagged "acp" when distances tie.
    for rec in loader.scenarios() {
        if let Some(sprompt) = rec.scenario.effective_initial_prompt() {
            let dist = levenshtein(prompt, &sprompt);
            match &mut best {
                Some((best_rec, cur)) => {
                    if dist < *cur
                        || (dist == *cur
                            && rec.scenario.tags.contains(&"acp".to_string())
                            && !best_rec.scenario.tags.contains(&"acp".to_string()))
                    {
                        *cur = dist;
                        *best.as_mut().unwrap() = (rec, dist);
                    }
                }
                None => best = Some((rec, dist)),
            }
        }
    }
    best
}

fn levenshtein(a: &str, b: &str) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }

    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut curr: Vec<usize> = Vec::with_capacity(b.len() + 1);
        curr.push(i + 1);
        for (j, cb) in b.chars().enumerate() {
            let substitution = if ca == cb { prev[j] } else { prev[j] + 1 };
            let insertion = curr[j] + 1;
            let deletion = prev[j + 1] + 1;
            curr.push(substitution.min(insertion).min(deletion));
        }
        prev = curr;
    }
    prev[b.len()]
}
