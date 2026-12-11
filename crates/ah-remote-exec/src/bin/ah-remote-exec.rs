// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-remote-exec` — ad-hoc CLI for the `ah-remote-exec` library.
//!
//! M22 deliverable per `specs/Existing-VM-Fleet-Setup.md` §3
//! and `reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org`.
//!
//! # Usage
//!
//! ```text
//! ah-remote-exec --host user@host [opts] -- <command> [args...]
//! ```
//!
//! ## Examples
//!
//! ```bash
//! # Run a one-shot command, key-based auth, default 60s timeout.
//! ah-remote-exec --host agent@vm1 -i ~/.ssh/id_ed25519 -- uname -a
//!
//! # Per-call timeout override (300s) + JSON event stream on stderr.
//! ah-remote-exec --host agent@vm1 --timeout 300 --json-events \
//!   -- bash -lc "cargo build --release"
//!
//! # Password auth via sshpass.
//! ah-remote-exec --host install@vm1 --password install --os linux \
//!   -- whoami
//! ```
//!
//! ## Output
//!
//! - Default: forwards remote stdout to local stdout and remote stderr
//!   to local stderr line-by-line as they arrive (via the
//!   `RemoteExecEvent::CommandStdout/Stderr` stream), then exits with
//!   the remote process's exit code.
//!
//! - `--json-events`: writes one line-delimited
//!   `RemoteExecEvent` JSON record per event to stderr (in addition
//!   to the regular stdout forwarding). Useful for shell pipelines
//!   that want machine-readable progress.

use ah_logging::{CliLogLevel, CliLoggingArgs};
use anyhow::{Context, Result, anyhow};
use clap::Parser;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

use ah_remote_exec::{
    AuthMethod, ExecOptions, OperatingSystem, RemoteExecEvent, RemoteExecutor, RemoteHost,
    SshConfig, SshRemoteExecutor,
};

/// CLI for ad-hoc SSH execution through the AH `ah-remote-exec` library.
#[derive(Parser, Debug)]
#[command(name = "ah-remote-exec", version, about, long_about = None)]
struct Cli {
    /// Remote host in `user@host[:port]` form. Required.
    #[arg(long)]
    host: String,

    /// SSH private key path. Mutually exclusive with --password and
    /// --use-agent.
    #[arg(short = 'i', long = "identity")]
    identity: Option<PathBuf>,

    /// Password for sshpass-based auth. Mutually exclusive with
    /// --identity and --use-agent.
    #[arg(long)]
    password: Option<String>,

    /// Use the running SSH agent (SSH_AUTH_SOCK). Default if no other
    /// auth method is supplied.
    #[arg(long)]
    use_agent: bool,

    /// Per-call timeout in seconds. Overrides any global default.
    /// Default: 60.
    #[arg(long, default_value_t = 60)]
    timeout: u64,

    /// Disable host-key checking (StrictHostKeyChecking=no +
    /// UserKnownHostsFile=/dev/null). Useful for ephemeral VMs.
    #[arg(long, default_value_t = true)]
    no_host_key_check: bool,

    /// Disable ControlMaster. Default is enabled, matching the library
    /// default for performance.
    #[arg(long)]
    no_control_master: bool,

    /// Target OS for command-wrapping. `linux` = bash, `macos` = zsh,
    /// `windows` = powershell. Default: linux.
    #[arg(long, value_parser = parse_os, default_value = "linux")]
    os: OperatingSystem,

    /// Emit a JSON-per-line `RemoteExecEvent` stream on stderr.
    #[arg(long)]
    json_events: bool,

    /// The standard `--log-level`, `--log-format`, `--log-dir` and
    /// `--log-file` flags (specs/Logging-Guidelines.md § Required CLI
    /// Parameters). They precede the `--` that starts the command.
    #[command(flatten)]
    logging: CliLoggingArgs,

    /// The command + args to execute on the remote host. Everything
    /// after `--` is treated as the command.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

fn parse_os(s: &str) -> std::result::Result<OperatingSystem, String> {
    match s.to_lowercase().as_str() {
        "linux" => Ok(OperatingSystem::Linux),
        "macos" | "darwin" => Ok(OperatingSystem::Macos),
        "windows" => Ok(OperatingSystem::Windows),
        other => Err(format!(
            "unknown os `{}` (expected linux|macos|windows)",
            other
        )),
    }
}

fn parse_host(s: &str) -> Result<(String, String, u16)> {
    // Accept `user@host`, `user@host:port`, or `host` (defaults to
    // current $USER + port 22).
    let (user, rest) = match s.split_once('@') {
        Some((u, r)) => (u.to_string(), r.to_string()),
        None => (
            std::env::var("USER").unwrap_or_else(|_| "root".to_string()),
            s.to_string(),
        ),
    };
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>().with_context(|| format!("bad port `{}`", p))?,
        ),
        None => (rest, 22u16),
    };
    Ok((user, host, port))
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // Logging goes through ah_logging, whose writer scrubs credentials from
    // every record (FOBS-AREQ4): an ssh error echoing a token cannot reach
    // the log. Default WARN on stderr (`RUST_LOG` and `--log-level` raise
    // it): the CLI itself doesn't log noisily; the library does, mostly at
    // debug.
    let _logging_guard =
        cli.logging
            .clone()
            .init_with_default_level("ah-remote-exec", false, CliLogLevel::Warn)?;

    // Validate auth combinations: at most one of identity/password/agent.
    let auth_count = [
        cli.identity.is_some(),
        cli.password.is_some(),
        cli.use_agent,
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if auth_count > 1 {
        return Err(anyhow!(
            "--identity, --password, and --use-agent are mutually exclusive"
        ));
    }

    let auth = if let Some(path) = cli.identity {
        AuthMethod::KeyFile { path }
    } else if let Some(password) = cli.password {
        AuthMethod::Password { password }
    } else {
        // Default to agent auth — matches the convention for
        // interactive ad-hoc invocation.
        AuthMethod::Agent
    };

    let (username, host_addr, port) = parse_host(&cli.host)?;

    let config = SshConfig {
        disable_host_key_check: cli.no_host_key_check,
        use_control_master: !cli.no_control_master,
        ..SshConfig::default()
    };

    let remote_host = RemoteHost {
        host: host_addr,
        port,
        username,
        auth,
        os: cli.os,
        tags: Vec::new(),
    };

    let executor = SshRemoteExecutor::new(remote_host, config)
        .await
        .context("creating SshRemoteExecutor")?;

    // Spawn an event listener: forwards stdout/stderr to local stdio,
    // optionally also writes the raw JSON event to stderr.
    let (tx, mut rx) = mpsc::channel::<RemoteExecEvent>(256);
    let json_events = cli.json_events;
    let event_task = tokio::spawn(async move {
        use std::io::Write;
        let stdout = std::io::stdout();
        let stderr = std::io::stderr();
        while let Some(event) = rx.recv().await {
            if json_events {
                if let Ok(line) = serde_json::to_string(&event) {
                    let _ = writeln!(stderr.lock(), "{}", line);
                }
            }
            match &event {
                RemoteExecEvent::CommandStdout { line } => {
                    let _ = writeln!(stdout.lock(), "{}", line);
                }
                RemoteExecEvent::CommandStderr { line } => {
                    let _ = writeln!(stderr.lock(), "{}", line);
                }
                _ => {}
            }
        }
    });

    let opts = ExecOptions::new(Duration::from_secs(cli.timeout)).with_events(tx);
    // Join the command argv into a single shell-string. The library
    // wraps it for the target OS shell automatically.
    let command = cli.command.join(" ");

    let result = executor.exec_with_options(&command, opts).await;

    // Drain the event task. The Sender was dropped when the
    // `exec_with_options` future resolved (because `opts` was moved
    // in), so the receiver will see channel-closed and the task
    // returns.
    let _ = event_task.await;

    // `process::exit` runs no destructors, so the logging guard would never
    // write the records still queued for a log file.
    ah_logging::flush_before_exit();
    match result {
        Ok(output) => std::process::exit(output.exit_code),
        Err(e) => {
            // reason: CLI binary entrypoint reports fatal errors to the
            // operator's terminal; structured logging is not appropriate
            // here.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("ah-remote-exec: {}", e);
            }
            std::process::exit(1);
        }
    }
}
