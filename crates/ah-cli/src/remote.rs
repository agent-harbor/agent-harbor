// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah task --remote` resolution and wiring (SSH-Remote-Sessions M4).
//!
//! This module turns the `--remote*` CLI flags (and the matching config-schema
//! keys) into an [`ah_remote_exec::RemoteHost`] + [`ah_remote_exec::AuthMethod`]
//! and an [`ah_remote_session::RemoteSessionConfig`], opens the
//! [`RemoteSession`](ah_remote_session::RemoteSession) orchestrator built in M1,
//! and produces the environment-variable set that points the locally-launched
//! agent's two interpose shims at the *forwarded* daemon sockets:
//!
//! - the AgentHarborFS interpose shim runs FD-less (`AGENTHARBORFS_INTERPOSE_REMOTE=1`)
//!   against the forwarded FS socket (M2), and
//! - the command-trace passthrough recorder is routed to the forwarded
//!   command-exec socket (`AH_REMOTE_COMMAND_EXEC_SOCKET`, the M3 selection hook
//!   in `ah-tui/src/record.rs`).
//!
//! The env vars are attached to the launch parameters, which the agent executor
//! sets on the spawned agent process (`ah agent record …`), so the whole
//! downstream UX (branch creation, recording, the session socket, followers)
//! flows through unchanged — only the *source* of the files and the PTY moves to
//! the remote host.
//!
//! @spec specs/SSH-Remote-Sessions.md §3, §4.1, §4.5, §4.6

use std::path::PathBuf;

use ah_domain_types::OperatingSystem;
use ah_domain_types::starting_point::StartingPointMode;
use ah_remote_exec::{AuthMethod, RemoteHost, SshConfig};
use ah_remote_session::ServerMode;
use anyhow::{Context, Result, bail};

/// Hidden recorder env var carrying structured remote starting-point metadata.
///
/// The payload intentionally records only mode/selector behavior, not remote
/// targets, usernames, keys, passwords, or any other auth material.
pub const AH_RECORD_REMOTE_STARTING_POINT_ENV: &str = "AH_RECORD_REMOTE_STARTING_POINT";

/// CLI flags for `ah task --remote`.
///
/// Flattened into [`crate::task::TaskCreateArgs`]. Absent `--remote`, every
/// field is `None`/`false` and the task runs locally exactly as before.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct RemoteTaskArgs {
    /// Run the session against a remote host reached over SSH.
    ///
    /// Value form: `user@host[:port]`. When set, the agent runs locally but its
    /// filesystem operations and launched commands execute on the remote host.
    #[arg(long = "remote", value_name = "USER@HOST[:PORT]")]
    pub remote: Option<String>,

    /// SSH private key file for `--remote` authentication.
    #[arg(long = "remote-key", value_name = "PATH", group = "remote_auth")]
    pub remote_key: Option<PathBuf>,

    /// Use password authentication (via `sshpass`) for `--remote`.
    ///
    /// The password is read from the `AH_REMOTE_PASSWORD` environment variable
    /// so it never appears in the process argv or shell history.
    #[arg(long = "remote-password", group = "remote_auth")]
    pub remote_password: bool,

    /// Use the running SSH agent (`SSH_AUTH_SOCK`) for `--remote`.
    #[arg(long = "remote-agent", group = "remote_auth")]
    pub remote_agent: bool,

    /// Operating system of the remote host (optional hint; probed otherwise).
    #[arg(long = "remote-os", value_enum, value_name = "linux|macos|windows")]
    pub remote_os: Option<OperatingSystem>,

    /// Remote working directory to root the AgentHarborFS session in.
    #[arg(long = "remote-workdir", value_name = "PATH")]
    pub remote_workdir: Option<PathBuf>,

    /// Release URL the **remote target** downloads the daemon binary from when
    /// the local host has no binary matching the remote OS/arch (M11, §4.3).
    ///
    /// With `--daemon-url` set the provisioner uses the spec's
    /// "local-if-available-else-download" policy: a matching local binary is
    /// SCP-uploaded; otherwise the target fetches this URL with `curl`/`wget`.
    /// Requires `--daemon-sha256` so the downloaded artifact is checksum-verified
    /// before launch.
    #[arg(long = "daemon-url", value_name = "URL", requires = "daemon_sha256")]
    pub daemon_url: Option<String>,

    /// Expected SHA-256 (lowercase hex) of the daemon artifact at `--daemon-url`.
    /// A mismatch on the target is a hard error (the artifact is never launched).
    #[arg(long = "daemon-sha256", value_name = "HEX")]
    pub daemon_sha256: Option<String>,

    /// Server-backend mode for the remote session (in-place by default).
    ///
    /// Not parsed as `ah task --remote` flags (`--agentharborfs` belongs to
    /// `ah ssh`/`ah winrm`, and `ah task` parses its `--sandbox` itself: with a
    /// remote target it is refused, as `ah ssh --sandbox` is). It is populated
    /// programmatically by `ah ssh`
    /// / `ah winrm` from their `--agentharborfs`/`--sandbox` knobs so both entry points
    /// share one launch path. Left at its default (in-place, no sandbox) for the
    /// plain `ah task --remote` alias.
    #[arg(skip)]
    pub mode: RemoteModeArgs,

    /// Transport flavour (SSH for `ah task --remote`/`ah ssh`; WinRM for
    /// `ah winrm`). Populated programmatically; defaults to SSH.
    #[arg(skip)]
    pub transport: RemoteTransport,
}

/// Typed errors for the remote-session transports.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RemoteTransportError {
    /// The WinRM transport is scaffolded (it parses + resolves) but cannot yet
    /// open a session: full Windows execution lands in M6.
    #[error(
        "the WinRM transport (`ah winrm`) is not yet implemented: \
         Windows remote-session support lands in M6. The target was parsed and \
         resolved successfully, but no WinRM session can be opened yet."
    )]
    WinrmNotYetImplemented,
}

/// Construct the documented "WinRM not yet implemented" error returned when an
/// `ah winrm` session is actually opened (parsing + resolution still succeed).
pub fn winrm_not_yet_implemented_error() -> RemoteTransportError {
    RemoteTransportError::WinrmNotYetImplemented
}

/// A managed starting-point selector supplied on a remote session command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteStartingPointSelector {
    /// `--starting-point MODE|ID`.
    StartingPoint(StartingPointMode),
    /// `--from-snapshot ID`.
    FromSnapshot(String),
}

impl std::fmt::Display for RemoteStartingPointSelector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StartingPoint(mode) => {
                write!(f, "--starting-point {}", starting_point_label(mode))
            }
            Self::FromSnapshot(id) => write!(f, "--from-snapshot {id}"),
        }
    }
}

/// Typed remote starting-point boundary errors.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RemoteStartingPointError {
    /// The default remote backend operates on the existing remote workdir and
    /// has no managed starting-point provider.
    #[error(
        "remote in-place mode uses the existing remote workdir and does not \
         support managed starting-point selectors (got {selector}); omit the \
         selector, or use local/VM/devcontainer managed starting points"
    )]
    InPlaceManagedSelector {
        /// The unsupported selector.
        selector: RemoteStartingPointSelector,
    },

    /// The overlay backend can eventually support remote snapshots, but that
    /// provider wiring is not present yet.
    #[error(
        "remote AgentHarborFS/sandbox starting-point selectors are not wired yet \
         (got {selector} in {mode} mode); omit the selector for now or use \
         local/VM/devcontainer managed starting points until remote AgentHarborFS \
         provider support is wired"
    )]
    AgentHarborFsSelectorDeferred {
        /// The unsupported selector.
        selector: RemoteStartingPointSelector,
        /// User-selected remote mode (`agentharborfs` or `sandbox`).
        mode: String,
    },
}

/// Structured metadata recorded in the AHR `session_metadata` payload for
/// remote sessions.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoteStartingPointMetadata {
    /// Transport flavor, without host/auth details.
    pub transport: String,
    /// User-selected remote mode (`in-place`, `agentharborfs`, or `sandbox`).
    pub mode: String,
    /// Daemon backend mode (`in-place` or `agentharborfs`).
    pub server_mode: String,
    /// Sandbox profile name when `--sandbox <profile>` selected sandbox mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox_profile: Option<String>,
    /// Managed starting-point selector behavior for this remote session.
    pub starting_point: RemoteStartingPointBehaviorMetadata,
}

impl RemoteStartingPointMetadata {
    /// Serialize this metadata as the hidden recorder env payload.
    pub fn to_record_env_value(&self) -> Result<String> {
        serde_json::to_string(self).context("serialize remote starting-point metadata")
    }
}

/// Metadata for the managed starting-point boundary on a remote session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoteStartingPointBehaviorMetadata {
    /// Whether a managed starting-point provider was selected. Currently `false`
    /// for all accepted remote modes.
    pub managed: bool,
    /// Original selector, when one was accepted. Currently `None` because all
    /// explicit remote selectors are rejected/deferred.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// Stable behavior label.
    pub behavior: String,
}

/// The transport flavour used to reach the remote host.
///
/// `ah ssh` selects [`RemoteTransport::Ssh`] (Linux/macOS, OpenSSH); `ah winrm`
/// selects [`RemoteTransport::Winrm`] (Windows, WinRM). The two share the session
/// model and the mode knobs and differ only in the transport/auth and the per-OS
/// injection + PTY backends (SSH-Remote-Sessions §1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RemoteTransport {
    /// OpenSSH transport (Linux/macOS remote targets). The default.
    #[default]
    Ssh,
    /// WinRM transport (Windows remote targets). The transport is scaffolded but
    /// not yet executable — actually opening a WinRM session returns a documented
    /// not-yet-implemented error (full Windows execution lands in M6).
    Winrm,
}

fn transport_label(transport: RemoteTransport) -> &'static str {
    match transport {
        RemoteTransport::Ssh => "ssh",
        RemoteTransport::Winrm => "winrm",
    }
}

fn server_mode_label(server_mode: ServerMode) -> &'static str {
    match server_mode {
        ServerMode::InPlace => "in-place",
        ServerMode::AgentHarborFs => "agentharborfs",
    }
}

fn selected_mode_label(mode: &ResolvedRemoteMode) -> &'static str {
    if mode.sandbox_profile.is_some() {
        "sandbox"
    } else {
        server_mode_label(mode.server_mode)
    }
}

fn starting_point_label(mode: &StartingPointMode) -> String {
    match mode {
        StartingPointMode::Auto => "auto".to_string(),
        StartingPointMode::Clean => "clean".to_string(),
        StartingPointMode::Dirty => "dirty".to_string(),
        StartingPointMode::Specific(id) => id.as_str().to_owned(),
    }
}

/// Server-backend mode knobs shared by `ah ssh` / `ah winrm`
/// (SSH-Remote-Sessions §1.1, §3).
///
/// Off by default: a remote session runs in **in-place mode, no sandbox** — file
/// ops and commands apply directly to the remote's real filesystem.
///
/// - `--agentharborfs` selects the AgentHarborFS overlay backend (`ServerMode::AgentHarborFs`):
///   copy-on-write + snapshots.
/// - `--sandbox <profile>` selects the sandboxed backend: the overlay plus the
///   platform sandbox profile. The two flags are mutually exclusive.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct RemoteModeArgs {
    /// Run the remote daemon with the AgentHarborFS overlay backend (copy-on-write +
    /// snapshots) instead of the default in-place real-filesystem backend.
    #[arg(long = "agentharborfs")]
    pub agentharborfs: bool,

    /// The sandbox selection and override flags every launching command
    /// shares (`crate::sandbox_selection`). They select the spec the session's
    /// agent runs under, as for `ah task`; an explicit selection
    /// (`--sandbox[=NAME]`, `--sandbox-profile NAME`) also selects the remote
    /// daemon's sandboxed backend (the AgentHarborFS overlay plus the named
    /// profile).
    ///
    /// NOTE: applying the profile *on the remote* is not yet implemented, so a
    /// launch that asks for one is refused
    /// (`TaskCreateArgs::refuse_sandbox_elsewhere`); the profile is carried in
    /// [`ResolvedRemoteMode::sandbox_profile`].
    #[command(flatten)]
    pub sandbox_selection: crate::sandbox_selection::SandboxSelectionArgs,

    /// See [`Self::sandbox_selection`].
    #[command(flatten)]
    pub sandbox_overrides: crate::sandbox_selection::SandboxOverrideArgs,
}

impl RemoteModeArgs {
    /// The profile an explicit selection names for the remote backend: the
    /// named profile, or the default (`local`) for a bare `--sandbox`; `None`
    /// when no sandbox was explicitly asked for.
    pub fn explicit_sandbox_profile(&self) -> Option<String> {
        let selection = &self.sandbox_selection;
        if !selection.requests_a_sandbox() {
            return None;
        }
        Some(
            selection
                .sandbox_profile
                .clone()
                .or_else(|| selection.sandbox.clone().filter(|name| !name.is_empty()))
                .or_else(|| selection.sandbox_type.clone())
                .unwrap_or_else(|| ah_config_types::sandbox_profiles::DEFAULT_PROFILE.to_string()),
        )
    }
}

/// The fully-resolved server-backend selection for a remote session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRemoteMode {
    /// The daemon backend to launch (`InPlace` by default; `AgentHarborFs` for both
    /// `--agentharborfs` and `--sandbox`).
    pub server_mode: ServerMode,
    /// The requested sandbox profile, when `--sandbox <profile>` was given. The
    /// backend is the overlay (`server_mode == AgentHarborFs`); the profile is recorded
    /// so the daemon launch can apply it once remote-side sandbox application is
    /// implemented (M6/hardening). `None` for in-place and plain `--agentharborfs`.
    pub sandbox_profile: Option<String>,
}

impl Default for ResolvedRemoteMode {
    /// The spec default: in-place, no sandbox (SSH-Remote-Sessions §1.3).
    fn default() -> Self {
        Self {
            server_mode: ServerMode::InPlace,
            sandbox_profile: None,
        }
    }
}

impl ResolvedRemoteMode {
    /// `true` when `--sandbox <profile>` was selected but the remote-side profile
    /// application is not yet implemented. A launch refuses such a request
    /// (`TaskCreateArgs::refuse_sandbox_elsewhere`).
    pub fn sandbox_not_yet_applied(&self) -> bool {
        self.sandbox_profile.is_some()
    }
}

/// Resolve the server-backend mode from the `--agentharborfs`/`--sandbox` knobs.
///
/// Defaults to in-place / no sandbox. `--agentharborfs` selects the overlay backend;
/// `--sandbox <profile>` selects the overlay backend AND records the profile.
/// The two flags are mutually exclusive (enforced by clap's `remote_mode`
/// group, and re-checked here for the programmatic callers).
pub fn resolve_remote_mode(args: &RemoteModeArgs) -> Result<ResolvedRemoteMode> {
    let explicit = args.explicit_sandbox_profile();
    if args.agentharborfs && explicit.is_some() {
        bail!("--agentharborfs and --sandbox are mutually exclusive");
    }
    if let Some(profile) = explicit {
        if profile.trim().is_empty() {
            bail!("--sandbox requires a non-empty profile name");
        }
        return Ok(ResolvedRemoteMode {
            // The sandbox backend is the overlay plus a platform profile; select
            // the overlay path and carry the profile for the daemon launch.
            server_mode: ServerMode::AgentHarborFs,
            sandbox_profile: Some(profile),
        });
    }
    if args.agentharborfs {
        return Ok(ResolvedRemoteMode {
            server_mode: ServerMode::AgentHarborFs,
            sandbox_profile: None,
        });
    }
    Ok(ResolvedRemoteMode::default())
}

/// A fully-resolved remote target: the host/auth to connect with plus the
/// optional remote workdir. Produced by [`resolve_remote_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRemoteTarget {
    /// The SSH host (username, host, port, auth, os).
    pub host: RemoteHost,
    /// Optional remote working directory (`--remote-workdir`).
    pub workdir: Option<PathBuf>,
}

/// A fully-resolved remote session config: the transport flavour, the connection
/// target, and the server-backend mode. This is the single value both `ah ssh`
/// and the `ah task --remote` alias funnel through, so the two produce an
/// **identical** resolved config for the same inputs (the alias requirement,
/// SSH-Remote-Sessions §1.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRemoteSession {
    /// The transport flavour (SSH for `ah ssh` / `ah task --remote`; WinRM for
    /// `ah winrm`).
    pub transport: RemoteTransport,
    /// The resolved host + optional workdir.
    pub target: ResolvedRemoteTarget,
    /// The resolved server-backend mode (in-place by default).
    pub mode: ResolvedRemoteMode,
}

/// Resolve a complete remote session config from the connection flags, the mode
/// knobs, the transport flavour, and the config defaults.
///
/// Returns `Ok(None)` when no target is present (a local task — unchanged
/// behavior). Both the `ah ssh` command and the `ah task --remote` alias call
/// this with the SAME inputs for the same user request, so their resolved
/// configs are byte-for-byte equal (the alias invariant).
pub fn resolve_remote_session(
    transport: RemoteTransport,
    target_args: &RemoteTaskArgs,
    mode_args: &RemoteModeArgs,
    defaults: &RemoteConfigDefaults,
    password_from_env: Option<String>,
) -> Result<Option<ResolvedRemoteSession>> {
    let target = match resolve_remote_target(target_args, defaults, password_from_env)? {
        Some(t) => t,
        None => return Ok(None),
    };
    let mode = resolve_remote_mode(mode_args)?;
    Ok(Some(ResolvedRemoteSession {
        transport,
        target,
        mode,
    }))
}

/// Return the explicit managed remote selector, if the user supplied one.
///
/// `--from-snapshot` conflicts with `--starting-point` at the clap layer and is
/// still treated as highest priority here for programmatic callers.
pub fn remote_starting_point_selector(
    from_snapshot: &Option<String>,
    starting_point: &Option<StartingPointMode>,
) -> Option<RemoteStartingPointSelector> {
    from_snapshot
        .as_ref()
        .map(|id| RemoteStartingPointSelector::FromSnapshot(id.clone()))
        .or_else(|| {
            starting_point
                .as_ref()
                .map(|mode| RemoteStartingPointSelector::StartingPoint(mode.clone()))
        })
}

/// Validate and describe remote starting-point behavior for a resolved session.
///
/// This is intentionally shared by `ah ssh`, `ah winrm`, and `ah task --remote`:
/// all three entry points resolve to [`ResolvedRemoteSession`] before this
/// boundary is applied, so in-place and AgentHarborFS/sandbox selector behavior cannot
/// diverge between surfaces.
pub fn validate_remote_starting_point_behavior(
    session: &ResolvedRemoteSession,
    from_snapshot: &Option<String>,
    starting_point: &Option<StartingPointMode>,
) -> std::result::Result<RemoteStartingPointMetadata, RemoteStartingPointError> {
    let selector = remote_starting_point_selector(from_snapshot, starting_point);
    match (session.mode.server_mode, selector) {
        (ServerMode::InPlace, Some(selector)) => {
            Err(RemoteStartingPointError::InPlaceManagedSelector { selector })
        }
        (ServerMode::AgentHarborFs, Some(selector)) => {
            Err(RemoteStartingPointError::AgentHarborFsSelectorDeferred {
                selector,
                mode: selected_mode_label(&session.mode).to_string(),
            })
        }
        (ServerMode::InPlace, None) => Ok(RemoteStartingPointMetadata {
            transport: transport_label(session.transport).to_string(),
            mode: selected_mode_label(&session.mode).to_string(),
            server_mode: server_mode_label(session.mode.server_mode).to_string(),
            sandbox_profile: session.mode.sandbox_profile.clone(),
            starting_point: RemoteStartingPointBehaviorMetadata {
                managed: false,
                selector: None,
                behavior: "existing-remote-workdir".to_string(),
            },
        }),
        (ServerMode::AgentHarborFs, None) => Ok(RemoteStartingPointMetadata {
            transport: transport_label(session.transport).to_string(),
            mode: selected_mode_label(&session.mode).to_string(),
            server_mode: server_mode_label(session.mode.server_mode).to_string(),
            sandbox_profile: session.mode.sandbox_profile.clone(),
            starting_point: RemoteStartingPointBehaviorMetadata {
                managed: false,
                selector: None,
                behavior: "overlay-no-managed-starting-point".to_string(),
            },
        }),
    }
}

/// Default config-schema values for a remote target (mirrors the flags), used
/// for non-interactive runs. Populated from the `[remote]` config table.
#[derive(Debug, Clone, Default)]
pub struct RemoteConfigDefaults {
    /// Default `user@host[:port]`.
    pub target: Option<String>,
    /// Default key-file path.
    pub key: Option<PathBuf>,
    /// Default auth method name: `key` / `password` / `agent`.
    pub auth: Option<String>,
    /// Default remote OS.
    pub os: Option<OperatingSystem>,
    /// Default remote workdir.
    pub workdir: Option<PathBuf>,
}

impl RemoteConfigDefaults {
    /// Extract remote defaults from the merged config JSON (`[remote]` table).
    ///
    /// Recognized keys (all optional):
    /// - `remote.target` — default `user@host[:port]`
    /// - `remote.key` — default key-file path
    /// - `remote.auth` — `key` | `password` | `agent`
    /// - `remote.os` — `linux` | `macos` | `windows`
    /// - `remote.workdir` — default remote working directory
    pub fn from_config_json(json: &serde_json::Value) -> Self {
        let table = json.get("remote");
        let get_str = |k: &str| -> Option<String> {
            table.and_then(|t| t.get(k)).and_then(|v| v.as_str()).map(|s| s.to_string())
        };
        let os = get_str("os").and_then(|s| match s.to_ascii_lowercase().as_str() {
            "linux" => Some(OperatingSystem::Linux),
            "macos" => Some(OperatingSystem::Macos),
            "windows" => Some(OperatingSystem::Windows),
            _ => None,
        });
        Self {
            target: get_str("target"),
            key: get_str("key").map(PathBuf::from),
            auth: get_str("auth"),
            os,
            workdir: get_str("workdir").map(PathBuf::from),
        }
    }
}

/// Parse a `user@host[:port]` connection spec into its parts.
///
/// Returns `(username, host, port)`. The port defaults to `None` (caller
/// substitutes 22). Errors on a missing `user@` or an empty host.
pub fn parse_connection_spec(spec: &str) -> Result<(String, String, Option<u16>)> {
    let spec = spec.trim();
    if spec.is_empty() {
        bail!("--remote target is empty; expected user@host[:port]");
    }
    let (user, rest) = spec.split_once('@').with_context(|| {
        format!("--remote target '{spec}' must be of the form user@host[:port]")
    })?;
    if user.is_empty() {
        bail!("--remote target '{spec}' has an empty username");
    }
    // IPv6 literals in brackets are out of scope for v1; split on the last ':'
    // to allow a trailing port while leaving bare hosts untouched.
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            let port: u16 = p
                .parse()
                .with_context(|| format!("--remote target '{spec}' has an invalid port '{p}'"))?;
            (h, Some(port))
        }
        _ => (rest, None),
    };
    if host.is_empty() {
        bail!("--remote target '{spec}' has an empty host");
    }
    Ok((user.to_string(), host.to_string(), port))
}

/// The `user@host[:port]` a launch runs against: `--remote`, else the
/// configured default; `None` for a local task.
pub fn remote_target_spec<'a>(
    args: &'a RemoteTaskArgs,
    defaults: &'a RemoteConfigDefaults,
) -> Option<&'a str> {
    args.remote.as_deref().or(defaults.target.as_deref())
}

/// Resolve the remote target from CLI flags layered over config defaults.
///
/// Returns `Ok(None)` when neither `--remote` nor a config default target is
/// present (local task — unchanged behavior). Returns `Ok(Some(_))` with a fully
/// built [`RemoteHost`] otherwise. The auth precedence is: explicit flag wins,
/// then the config default, then key-file if a key path is available, otherwise
/// the SSH agent.
///
/// `password` is read from `AH_REMOTE_PASSWORD` (never from argv).
pub fn resolve_remote_target(
    args: &RemoteTaskArgs,
    defaults: &RemoteConfigDefaults,
    password_from_env: Option<String>,
) -> Result<Option<ResolvedRemoteTarget>> {
    let Some(target) = remote_target_spec(args, defaults) else {
        return Ok(None);
    };

    let (username, host, port) = parse_connection_spec(target)?;

    let os = args.remote_os.or(defaults.os).unwrap_or(OperatingSystem::Linux);

    // Resolve auth: explicit flags win, then config-default auth name, then a
    // key-file (flag or config), else the agent.
    let key = args.remote_key.clone().or_else(|| defaults.key.clone());
    let auth = if args.remote_password {
        let pw = password_from_env.ok_or_else(|| {
            anyhow::anyhow!(
                "--remote-password requires the password in the AH_REMOTE_PASSWORD env var"
            )
        })?;
        AuthMethod::password(pw)
    } else if args.remote_agent {
        AuthMethod::agent()
    } else if let Some(key_path) = &key {
        AuthMethod::key_file(key_path.clone())
    } else {
        // No explicit flag: fall back to the config-default auth name.
        match defaults.auth.as_deref() {
            Some("password") => {
                let pw = password_from_env.ok_or_else(|| {
                    anyhow::anyhow!(
                        "remote auth=password requires the password in the AH_REMOTE_PASSWORD env var"
                    )
                })?;
                AuthMethod::password(pw)
            }
            Some("agent") => AuthMethod::agent(),
            Some("key") => {
                let key_path = key.clone().ok_or_else(|| {
                    anyhow::anyhow!("remote auth=key requires --remote-key or a config key path")
                })?;
                AuthMethod::key_file(key_path)
            }
            // Nothing specified at all → SSH agent (the safe interactive default).
            _ => AuthMethod::agent(),
        }
    };

    let remote_host = RemoteHost {
        host,
        port: port.unwrap_or(22),
        username,
        auth,
        os,
        tags: Vec::new(),
    };

    let workdir = args.remote_workdir.clone().or_else(|| defaults.workdir.clone());

    Ok(Some(ResolvedRemoteTarget {
        host: remote_host,
        workdir,
    }))
}

/// Resolve the binary [`ProvisionSource`](ah_remote_session::deploy::ProvisionSource)
/// from the `--daemon-url`/`--daemon-sha256` flags (M11, §4.3).
///
/// * Neither flag → `Auto { fallback: None }`: SCP-upload the local binary;
///   error if absent (the historical behavior).
/// * Both flags → `Auto { fallback: Some(..) }`: prefer the local binary, fall
///   back to the on-target download (checksum-verified) when the local host has
///   no binary matching the remote OS/arch.
///
/// `--daemon-url` requires `--daemon-sha256` (enforced by clap and re-checked
/// here for programmatic callers).
pub fn resolve_provision_source(
    args: &RemoteTaskArgs,
) -> Result<ah_remote_session::deploy::ProvisionSource> {
    use ah_remote_session::deploy::{DownloadDescriptor, ProvisionSource};
    match (&args.daemon_url, &args.daemon_sha256) {
        (Some(url), Some(sha)) => Ok(ProvisionSource::Auto {
            fallback: Some(DownloadDescriptor {
                url: url.clone(),
                sha256: sha.clone(),
                version: None,
            }),
        }),
        (Some(_), None) => bail!("--daemon-url requires --daemon-sha256 for checksum verification"),
        (None, _) => Ok(ProvisionSource::Auto { fallback: None }),
    }
}

/// Build the [`SshConfig`] used for a remote task session.
///
/// ControlMaster is always on (the forwards ride it). Host-key checking is left
/// at the secure default.
pub fn ssh_config_for_remote() -> SshConfig {
    SshConfig {
        use_control_master: true,
        ..SshConfig::default()
    }
}

/// Compute the env-var overrides that point the locally-launched agent's two
/// interpose shims at the forwarded remote daemon sockets.
///
/// * AgentHarborFS FS shim → forwarded FS socket, FD-less remote mode (M2).
/// * command-trace passthrough recorder → forwarded command-exec socket (M3).
///
/// The command-exec portion (the `AH_REMOTE_COMMAND_EXEC_SOCKET` selection
/// hook) is NOT hand-built here — it is sourced from the single
/// [`CommandRedirect`] decision via [`CommandRedirect::agent_env`], so the
/// native exec path and the ACP session agree on one routing target. For a
/// remote session the caller passes [`CommandRedirect::Remote`] built from the
/// same forwarded socket; [`CommandRedirect::Local`] contributes nothing.
///
/// `shim_path` is the local AgentHarborFS interpose shim library; when `None` (shim
/// not built) the `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES` entry is omitted and the
/// caller should treat the situation as an error for a remote session (the
/// agent's file ops would otherwise hit the real local FS).
pub fn remote_agent_env(
    local_fs_socket: &std::path::Path,
    command_redirect: &ah_running_agent::CommandRedirect,
    shim_path: Option<&std::path::Path>,
) -> Vec<(String, String)> {
    let mut env = Vec::new();

    if let Some(shim) = shim_path {
        let preload_var = if cfg!(target_os = "macos") {
            "DYLD_INSERT_LIBRARIES"
        } else {
            "LD_PRELOAD"
        };
        env.push((preload_var.to_string(), shim.to_string_lossy().into_owned()));
    }

    // FD-less remote AgentHarborFS interpose against the forwarded FS socket.
    env.push((
        "AGENTHARBORFS_INTERPOSE_SOCKET".to_string(),
        local_fs_socket.to_string_lossy().into_owned(),
    ));
    env.push((
        "AGENTHARBORFS_INTERPOSE_REMOTE".to_string(),
        "1".to_string(),
    ));
    env.push((
        "AGENTHARBORFS_INTERPOSE_ALLOWLIST".to_string(),
        "*".to_string(),
    ));

    // M3 selection hook: route the passthrough recorder to the remote
    // command-exec service. Sourced from the single `CommandRedirect` so the
    // native exec path and the ACP session share one routing decision.
    env.extend(command_redirect.agent_env());

    env
}

/// Locate the deployable `ah-remote-session-daemon` binary in the cargo target
/// directory (next to the running `ah` binary, or under `target/{debug,release}`).
///
/// Honors `AH_REMOTE_SESSION_DAEMON_BIN` for an explicit override (used by tests
/// and packaged installs).
pub fn find_remote_session_daemon() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AH_REMOTE_SESSION_DAEMON_BIN") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    const BIN: &str = "ah-remote-session-daemon";

    // Sibling of the current executable (installed / `target/<profile>/ah`
    // layout, and the `target/<profile>/deps/<test>` layout under nextest).
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(3) {
            let sibling = dir.join(BIN);
            if sibling.exists() {
                return Some(sibling);
            }
            // `…/deps/` → check the parent profile dir too.
            if dir.file_name().is_some_and(|n| n == "deps") {
                if let Some(profile_dir) = dir.parent() {
                    let candidate = profile_dir.join(BIN);
                    if candidate.exists() {
                        return Some(candidate);
                    }
                }
            }
        }
    }

    // Explicit `CARGO_TARGET_DIR` (set by the test harness / some installs).
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        for profile in ["release", "debug"] {
            let candidate = target_dir.join(profile).join(BIN);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn parse_spec_user_host() {
        let (u, h, p) = parse_connection_spec("alice@example.com").unwrap();
        assert_eq!(u, "alice");
        assert_eq!(h, "example.com");
        assert_eq!(p, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_spec_user_host_port() {
        let (u, h, p) = parse_connection_spec("bob@10.0.0.5:2222").unwrap();
        assert_eq!(u, "bob");
        assert_eq!(h, "10.0.0.5");
        assert_eq!(p, Some(2222));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_spec_errors() {
        assert!(parse_connection_spec("").is_err());
        assert!(parse_connection_spec("nohost").is_err());
        assert!(parse_connection_spec("@host").is_err());
        assert!(parse_connection_spec("user@").is_err());
    }

    /// `ah_task_without_remote_unchanged` (Layer 1): with no `--remote` flag and
    /// no config default target, the resolver returns `None`, so the task
    /// launcher takes the unchanged local path (no remote env, no session).
    ///
    /// @tag ah-cli ssh-remote-sessions m4
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_returns_none_without_remote() {
        let args = RemoteTaskArgs::default();
        let defaults = RemoteConfigDefaults::default();
        let resolved = resolve_remote_target(&args, &defaults, None).unwrap();
        assert!(
            resolved.is_none(),
            "no --remote and no config default must yield a local (None) target"
        );
    }

    /// Key-file auth maps to `AuthMethod::KeyFile` with the given path + port.
    ///
    /// @tag ah-cli ssh-remote-sessions m4
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_key_file_auth() {
        let args = RemoteTaskArgs {
            remote: Some("alice@host.example:2200".into()),
            remote_key: Some(PathBuf::from("/keys/id_ed25519")),
            ..Default::default()
        };
        let r = resolve_remote_target(&args, &RemoteConfigDefaults::default(), None)
            .unwrap()
            .expect("remote target resolved");
        assert_eq!(r.host.username, "alice");
        assert_eq!(r.host.host, "host.example");
        assert_eq!(r.host.port, 2200);
        assert_eq!(
            r.host.auth,
            AuthMethod::key_file(PathBuf::from("/keys/id_ed25519"))
        );
    }

    /// Agent auth maps to `AuthMethod::Agent`.
    ///
    /// @tag ah-cli ssh-remote-sessions m4
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_agent_auth() {
        let args = RemoteTaskArgs {
            remote: Some("bob@h".into()),
            remote_agent: true,
            ..Default::default()
        };
        let r = resolve_remote_target(&args, &RemoteConfigDefaults::default(), None)
            .unwrap()
            .unwrap();
        assert_eq!(r.host.auth, AuthMethod::agent());
        assert_eq!(r.host.port, 22, "default port when omitted");
    }

    /// Password auth pulls the secret from the env, never from argv.
    ///
    /// @tag ah-cli ssh-remote-sessions m4
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_password_auth_from_env() {
        let args = RemoteTaskArgs {
            remote: Some("carol@h".into()),
            remote_password: true,
            ..Default::default()
        };
        // Missing password env → error.
        assert!(resolve_remote_target(&args, &RemoteConfigDefaults::default(), None).is_err());
        // Provided password → AuthMethod::Password with the secret.
        let r = resolve_remote_target(
            &args,
            &RemoteConfigDefaults::default(),
            Some("s3cret".into()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(r.host.auth, AuthMethod::password("s3cret"));
    }

    /// Config defaults supply the target/auth/os/workdir when no flag is given,
    /// and explicit flags override config defaults.
    ///
    /// @tag ah-cli ssh-remote-sessions m4
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_config_defaults_and_flag_override() {
        let defaults = RemoteConfigDefaults {
            target: Some("dave@cfg-host".into()),
            key: Some(PathBuf::from("/cfg/key")),
            auth: Some("key".into()),
            os: Some(OperatingSystem::Macos),
            workdir: Some(PathBuf::from("/cfg/work")),
        };
        // No flags → use config defaults.
        let r = resolve_remote_target(&RemoteTaskArgs::default(), &defaults, None)
            .unwrap()
            .unwrap();
        assert_eq!(r.host.host, "cfg-host");
        assert_eq!(r.host.os, OperatingSystem::Macos);
        assert_eq!(r.host.auth, AuthMethod::key_file(PathBuf::from("/cfg/key")));
        assert_eq!(r.workdir, Some(PathBuf::from("/cfg/work")));

        // Flag overrides config default target + os.
        let args = RemoteTaskArgs {
            remote: Some("eve@flag-host".into()),
            remote_os: Some(OperatingSystem::Linux),
            ..Default::default()
        };
        let r2 = resolve_remote_target(&args, &defaults, None).unwrap().unwrap();
        assert_eq!(r2.host.host, "flag-host");
        assert_eq!(r2.host.username, "eve");
        assert_eq!(r2.host.os, OperatingSystem::Linux);
    }

    /// `--daemon-url`/`--daemon-sha256` resolve to an `Auto { fallback }`
    /// provision source; their absence yields upload-only `Auto`.
    ///
    /// @tag ah-cli ssh-remote-sessions m11 provision
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_provision_source_from_flags() {
        use ah_remote_session::deploy::ProvisionSource;

        // No flags → Auto, no fallback (historical SCP-only behavior).
        let none = resolve_provision_source(&RemoteTaskArgs::default()).unwrap();
        assert_eq!(none, ProvisionSource::Auto { fallback: None });

        // Both flags → Auto with a download fallback carrying url + checksum.
        let both = RemoteTaskArgs {
            remote: Some("u@h".into()),
            daemon_url: Some("http://h/daemon".into()),
            daemon_sha256: Some("deadbeef".into()),
            ..Default::default()
        };
        match resolve_provision_source(&both).unwrap() {
            ProvisionSource::Auto { fallback: Some(d) } => {
                assert_eq!(d.url, "http://h/daemon");
                assert_eq!(d.sha256, "deadbeef");
            }
            other => panic!("expected Auto with fallback, got {other:?}"),
        }

        // URL without checksum → error (re-checked beyond clap's `requires`).
        let url_only = RemoteTaskArgs {
            remote: Some("u@h".into()),
            daemon_url: Some("http://h/daemon".into()),
            ..Default::default()
        };
        assert!(resolve_provision_source(&url_only).is_err());
    }

    /// Reads `[remote]` defaults out of the merged config JSON.
    ///
    /// @tag ah-cli ssh-remote-sessions m4
    #[test]
    #[serial_test::parallel(env)]
    fn config_defaults_from_json() {
        let json = serde_json::json!({
            "remote": {
                "target": "u@h:2022",
                "key": "/k",
                "auth": "key",
                "os": "windows",
                "workdir": "/w"
            }
        });
        let d = RemoteConfigDefaults::from_config_json(&json);
        assert_eq!(d.target.as_deref(), Some("u@h:2022"));
        assert_eq!(d.key, Some(PathBuf::from("/k")));
        assert_eq!(d.auth.as_deref(), Some("key"));
        assert_eq!(d.os, Some(OperatingSystem::Windows));
        assert_eq!(d.workdir, Some(PathBuf::from("/w")));
    }

    /// The remote agent env wires both interpose shims at the forwarded sockets:
    /// FD-less AgentHarborFS FS mode + the M3 command-exec selection hook.
    ///
    /// @tag ah-cli ssh-remote-sessions m4
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    #[serial_test::parallel(env)]
    fn remote_agent_env_wires_both_shims() {
        let fs = PathBuf::from("/tmp/fs.sock");
        let redirect = ah_running_agent::CommandRedirect::Remote {
            command_exec_socket: PathBuf::from("/tmp/cmd.sock"),
            exec_nonce: None,
        };
        let shim = PathBuf::from("/lib/libagentharborfs_interpose_shim.so");
        let env = remote_agent_env(&fs, &redirect, Some(&shim));
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());

        let preload_var = if cfg!(target_os = "macos") {
            "DYLD_INSERT_LIBRARIES"
        } else {
            "LD_PRELOAD"
        };
        assert_eq!(get(preload_var), Some(shim.to_string_lossy().as_ref()));
        assert_eq!(get("AGENTHARBORFS_INTERPOSE_SOCKET"), Some("/tmp/fs.sock"));
        assert_eq!(get("AGENTHARBORFS_INTERPOSE_REMOTE"), Some("1"));
        assert_eq!(get("AGENTHARBORFS_INTERPOSE_ALLOWLIST"), Some("*"));
        // The command-exec routing var is sourced from the single CommandRedirect.
        assert_eq!(get("AH_REMOTE_COMMAND_EXEC_SOCKET"), Some("/tmp/cmd.sock"));

        // Without a shim path, the preload var is omitted (caller treats a
        // missing shim as a hard error for remote mode).
        let env2 = remote_agent_env(&fs, &redirect, None);
        assert!(env2.iter().all(|(k, _)| k != preload_var));

        // A `Local` redirect contributes no command-exec routing var.
        let env_local =
            remote_agent_env(&fs, &ah_running_agent::CommandRedirect::Local, Some(&shim));
        assert!(env_local.iter().all(|(k, _)| k != "AH_REMOTE_COMMAND_EXEC_SOCKET"));
    }
}
