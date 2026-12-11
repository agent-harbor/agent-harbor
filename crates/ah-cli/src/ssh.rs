// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah ssh` / `ah winrm` — the primary remote-session entry points
//! (SSH-Remote-Sessions M10).
//!
//! `ah ssh user@host[:port]` opens a remote agentic session over SSH against a
//! Linux/macOS host. By default it runs in **in-place mode, no sandbox**: the
//! agent's forwarded file ops and the remotely-launched commands act directly on
//! the remote's real filesystem under `--workdir` (SSH-Remote-Sessions §1.1,
//! §1.3). The `--agentharborfs` knob selects the AgentHarborFS overlay backend; `--sandbox
//! <profile>` selects the sandboxed backend (overlay + a platform profile).
//!
//! `ah winrm user@host` is the Windows/WinRM sibling. It shares this command's
//! session model and mode knobs but the WinRM transport is scaffolded only: it
//! parses and resolves, and returns a documented not-yet-implemented error when a
//! session is actually opened. Full Windows execution lands in M6 (§1.2, §6).
//!
//! Both commands funnel through the SAME `ah task --remote` launch path
//! ([`crate::task::TaskCreateArgs`]) so the resolved remote config (transport +
//! host/auth + backend mode) is identical to the retained `ah task --remote`
//! alias for the same inputs.
//!
//! @spec specs/SSH-Remote-Sessions.md §1.2, §1.3, §3

use std::path::PathBuf;

use ah_domain_types::OperatingSystem;
use ah_domain_types::starting_point::StartingPointMode;
use anyhow::Result;

use crate::remote::{RemoteModeArgs, RemoteTaskArgs, RemoteTransport};
use crate::task::TaskCreateArgs;

/// `ah ssh user@host[:port] …` — open a remote session over SSH.
#[derive(Debug, Clone, clap::Args)]
// `--sandbox <PROFILE>` always took its value as a separate word; it still may.
#[command(mut_arg("sandbox", |arg| arg.require_equals(false)))]
pub struct SshArgs {
    /// Remote target: `user@host[:port]`. Port defaults to 22.
    #[arg(value_name = "USER@HOST[:PORT]")]
    pub target: String,

    /// SSH private key file for authentication.
    #[arg(long = "key", value_name = "PATH", group = "ssh_auth")]
    pub key: Option<PathBuf>,

    /// Use password authentication (via `sshpass`). The password is read from the
    /// `AH_REMOTE_PASSWORD` environment variable so it never appears in argv.
    #[arg(long = "password", group = "ssh_auth")]
    pub password: bool,

    /// Use the running SSH agent (`SSH_AUTH_SOCK`).
    #[arg(long = "agent-auth", group = "ssh_auth")]
    pub agent_auth: bool,

    /// Operating system of the remote host (optional hint; probed otherwise).
    #[arg(long = "os", value_enum, value_name = "linux|macos|windows")]
    pub os: Option<OperatingSystem>,

    /// Remote working directory the session operates in (in-place real-FS root /
    /// overlay root). Defaults to the remote login directory.
    #[arg(long = "workdir", value_name = "PATH")]
    pub workdir: Option<PathBuf>,

    /// Release URL the remote target downloads the daemon binary from when the
    /// local host lacks one for the remote OS/arch (M11, §4.3). Requires
    /// `--daemon-sha256`.
    #[arg(long = "daemon-url", value_name = "URL", requires = "daemon_sha256")]
    pub daemon_url: Option<String>,

    /// Expected SHA-256 (lowercase hex) of the artifact at `--daemon-url`,
    /// verified on the target before launch.
    #[arg(long = "daemon-sha256", value_name = "HEX")]
    pub daemon_sha256: Option<String>,

    /// Server-backend mode knobs (`--agentharborfs` / `--sandbox <profile>`). Off by
    /// default (in-place, no sandbox).
    #[command(flatten)]
    pub mode: RemoteModeArgs,

    /// Coding agent to launch (e.g. `claude`, `codex`).
    #[arg(long = "agent", value_name = "TYPE[@VERSION]")]
    pub agents: Vec<String>,

    /// Use STRING as the task prompt.
    #[arg(long = "prompt", value_name = "TEXT")]
    pub prompt: Option<String>,

    /// Read the task prompt from FILE.
    #[arg(long = "prompt-file", value_name = "FILE")]
    pub prompt_file: Option<PathBuf>,

    /// Branch name for the session (positional in `ah task`; here a flag so the
    /// positional slot can be the connection target).
    #[arg(long = "branch", value_name = "BRANCH")]
    pub branch: Option<String>,

    /// Starting point mode or ID for workspace provisioning.
    ///
    /// Remote in-place mode uses the existing remote workdir and rejects this
    /// managed selector. Remote AgentHarborFS/sandbox selectors are parsed but
    /// explicitly deferred until remote provider support is wired.
    #[arg(long = "starting-point", value_name = "MODE|ID")]
    pub starting_point: Option<StartingPointMode>,

    /// Launch from a specific filesystem snapshot ID.
    ///
    /// This is parsed for parity with `ah task`, but remote in-place mode
    /// rejects it and remote AgentHarborFS/sandbox mode returns a typed deferred error
    /// until remote provider support is wired.
    #[arg(
        long = "from-snapshot",
        value_name = "ID",
        conflicts_with = "starting_point"
    )]
    pub from_snapshot: Option<String>,

    /// Trailing prompt words (after `--`), joined into the task prompt when
    /// neither `--prompt` nor `--prompt-file` is given.
    #[arg(last = true, value_name = "PROMPT")]
    pub prompt_words: Vec<String>,
}

impl SshArgs {
    /// Build the [`RemoteTaskArgs`] this command resolves to, carrying the
    /// transport flavour and the resolved mode knobs. This is the single place
    /// where the `ah ssh`/`ah winrm` surface maps onto the shared remote-task
    /// config, so the result is identical to what `ah task --remote` produces for
    /// equivalent inputs.
    pub fn to_remote_task_args(&self, transport: RemoteTransport) -> RemoteTaskArgs {
        RemoteTaskArgs {
            remote: Some(self.target.clone()),
            remote_key: self.key.clone(),
            remote_password: self.password,
            remote_agent: self.agent_auth,
            remote_os: self.os,
            remote_workdir: self.workdir.clone(),
            daemon_url: self.daemon_url.clone(),
            daemon_sha256: self.daemon_sha256.clone(),
            mode: RemoteModeArgs {
                agentharborfs: self.mode.agentharborfs,
                sandbox_selection: self.mode.sandbox_selection.clone(),
                sandbox_overrides: self.mode.sandbox_overrides.clone(),
            },
            transport,
        }
    }

    /// Assemble the full [`TaskCreateArgs`] for the shared launch path.
    fn to_task_create_args(&self, transport: RemoteTransport) -> TaskCreateArgs {
        let prompt = self.prompt.clone().or_else(|| {
            if self.prompt_words.is_empty() {
                None
            } else {
                Some(self.prompt_words.join(" "))
            }
        });
        TaskCreateArgs {
            branch: self.branch.clone(),
            prompt,
            prompt_file: self.prompt_file.clone(),
            agents: self.agents.clone(),
            starting_point: self.starting_point.clone(),
            from_snapshot: self.from_snapshot.clone(),
            remote: self.to_remote_task_args(transport),
            // The session's agent runs under the spec these flags select, as
            // an `ah task --remote` launch's does, except that with nothing
            // selected it runs unsandboxed, as the remote session itself runs
            // in place with no sandbox (SSH-Remote-Sessions §1.3;
            // `specs/CLI/sandbox.md` § Sandbox Profile Selection and Shared
            // Flags, decided 2026-12-01).
            sandbox_selection: self.mode.sandbox_selection.clone(),
            sandbox_overrides: self.mode.sandbox_overrides.clone(),
            default_sandbox_profile: crate::sandbox_selection::REMOTE_SESSION_DEFAULT_PROFILE,
            ..TaskCreateArgs::default()
        }
    }

    /// Run an `ah ssh` session (SSH transport).
    pub async fn run(
        self,
        global_config: Option<&str>,
        repo_override: Option<String>,
        fs_snapshots: crate::tui::FsSnapshotsType,
    ) -> Result<()> {
        self.run_with_transport(
            RemoteTransport::Ssh,
            global_config,
            repo_override,
            fs_snapshots,
        )
        .await
    }

    /// Run with an explicit transport flavour (shared by `ah ssh` / `ah winrm`).
    pub async fn run_with_transport(
        self,
        transport: RemoteTransport,
        global_config: Option<&str>,
        repo_override: Option<String>,
        fs_snapshots: crate::tui::FsSnapshotsType,
    ) -> Result<()> {
        let args = self.to_task_create_args(transport);
        args.run(global_config, repo_override, fs_snapshots, false).await
    }
}

/// `ah winrm user@host …` — the Windows/WinRM sibling of `ah ssh`.
///
/// Shares the entire surface of [`SshArgs`]; only the transport flavour differs.
/// The WinRM transport is scaffolded: it parses and resolves identically, but
/// opening a session returns the documented not-yet-implemented error (M6).
#[derive(Debug, Clone, clap::Args)]
pub struct WinrmArgs {
    #[command(flatten)]
    pub inner: SshArgs,
}

impl WinrmArgs {
    /// Run an `ah winrm` session (WinRM transport — currently resolves then
    /// returns the documented not-yet-implemented error on open).
    pub async fn run(
        self,
        global_config: Option<&str>,
        repo_override: Option<String>,
        fs_snapshots: crate::tui::FsSnapshotsType,
    ) -> Result<()> {
        self.inner
            .run_with_transport(
                RemoteTransport::Winrm,
                global_config,
                repo_override,
                fs_snapshots,
            )
            .await
    }
}
