// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent-hook run`: the hook shim an agent runs for a Shared Agent
//! Configuration hook (`specs/Shared-Agent-Configuration/Hooks.md`;
//! `specs/CLI/agent-config.md` § `ah agent-hook run`).
//!
//! A thin shell over [`ah_agents::agent_config::hooks::shim`]: read the
//! agent's payload from standard input, run the shim, and answer with its
//! standard output, standard error and exit status. Agents run it on every
//! hook event, so `main` dispatches it on the argv fast path
//! ([`crate::hook_fast_path`]) before the configuration, logging and the
//! runtime, none of which it uses: everything it needs is in the session's
//! snapshot, and nothing but its answer may reach its standard error, which
//! the agent passes to the model as the reason of a deny.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::agent_config::hooks::session::SESSION_ENV;
use ah_agents::agent_config::hooks::shim::{ShimInvocation, read_stdin, run};

/// `ah agent-hook`.
#[derive(clap::Args, Clone, Debug)]
pub struct AgentHookArgs {
    /// The subcommand.
    #[command(subcommand)]
    pub command: AgentHookCommand,
}

/// `ah agent-hook` subcommands.
#[derive(clap::Subcommand, Clone, Debug)]
pub enum AgentHookCommand {
    /// Run one Shared Agent Configuration hook for the agent that registered
    /// it: the agent's native payload on standard input, the agent's native
    /// answer on standard output, standard error and the exit status.
    Run(AgentHookRunArgs),
}

/// `ah agent-hook run`.
#[derive(clap::Args, Clone, Debug)]
pub struct AgentHookRunArgs {
    /// The session's hook snapshot, written at launch.
    #[arg(long)]
    pub session: PathBuf,
    /// The snapshot's digest (`sha256:<hex>`) as the registration carries it;
    /// a snapshot with another digest is refused.
    #[arg(long)]
    pub digest: String,
    /// The hook's `id`.
    pub hook_id: String,
}

impl AgentHookArgs {
    /// Run the subcommand; returns the process exit status.
    pub fn run(&self) -> i32 {
        match &self.command {
            AgentHookCommand::Run(args) => run_shim(&args.session, &args.digest, &args.hook_id),
        }
    }
}

/// Run the shim with this process's standard input and environment, write
/// its answer, and return its exit status.
pub fn run_shim(session: &Path, digest: &str, hook_id: &str) -> i32 {
    // An unreadable payload is the shim's to judge (`on-failure`), as an
    // unparsable one is: hand it nothing.
    let stdin = read_stdin().unwrap_or_default();
    let session_env = std::env::var(SESSION_ENV).ok();
    let outcome = run(&ShimInvocation {
        session_file: session,
        digest,
        hook_id,
        stdin: &stdin,
        session_env: session_env.as_deref(),
    });
    let _ = std::io::stdout().write_all(&outcome.stdout);
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().write_all(&outcome.stderr);
    let _ = std::io::stderr().flush();
    outcome.exit_code
}
