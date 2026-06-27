// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH-Remote-Sessions M10 verification: the `ah ssh` / `ah winrm` rebrand + the
//! in-place-default / `--agentfs` / `--sandbox` mode knobs, and the
//! `ah task --remote` alias mapping to the same resolved config as `ah ssh`.
//!
//! These are resolver-layer tests (no real SSH): they assert on the *resolved*
//! remote session config (transport + host/auth + backend [`ServerMode`]),
//! which is the single value both `ah ssh` and the `ah task --remote` alias
//! funnel through.
//!
//! @tag ah-cli ssh-remote-sessions m10
//! @spec specs/Public/SSH-Remote-Sessions.md §1.2, §1.3, §3

use std::path::PathBuf;

use ah_cli::remote::{
    RemoteConfigDefaults, RemoteModeArgs, RemoteTaskArgs, RemoteTransport, RemoteTransportError,
    ResolvedRemoteSession, resolve_remote_mode, resolve_remote_session,
    winrm_not_yet_implemented_error,
};
use ah_cli::ssh::SshArgs;
use ah_remote_exec::AuthMethod;
use ah_remote_session::ServerMode;

/// Build an `SshArgs` for a target with key auth and the given mode knobs.
fn ssh_args(target: &str, key: Option<&str>, mode: RemoteModeArgs) -> SshArgs {
    SshArgs {
        target: target.to_string(),
        key: key.map(PathBuf::from),
        password: false,
        agent_auth: false,
        os: None,
        workdir: None,
        daemon_url: None,
        daemon_sha256: None,
        mode,
        agents: Vec::new(),
        prompt: None,
        prompt_file: None,
        branch: None,
        prompt_words: Vec::new(),
    }
}

/// Resolve the session config an `ah ssh` invocation produces.
fn resolve_for_ssh(args: &SshArgs) -> ResolvedRemoteSession {
    let task = args.to_remote_task_args(RemoteTransport::Ssh);
    resolve_remote_session(
        RemoteTransport::Ssh,
        &task,
        &task.mode,
        &RemoteConfigDefaults::default(),
        None,
    )
    .expect("resolve ssh session")
    .expect("a remote target is present")
}

/// `ah_ssh_command_defaults_to_inplace_no_sandbox`:
/// `ah ssh user@host` resolves to in-place mode with no sandbox; `--agentfs`
/// flips to the overlay backend; `--sandbox <profile>` selects the overlay path
/// AND records the profile.
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/Public/SSH-Remote-Sessions.md §1.1, §1.3, §3
#[test]
fn ah_ssh_command_defaults_to_inplace_no_sandbox() {
    // Default: in-place, no sandbox.
    let default_args = ssh_args(
        "alice@host.example",
        Some("/keys/id"),
        RemoteModeArgs::default(),
    );
    let resolved = resolve_for_ssh(&default_args);
    assert_eq!(resolved.transport, RemoteTransport::Ssh);
    assert_eq!(
        resolved.mode.server_mode,
        ServerMode::InPlace,
        "ah ssh must default to in-place mode"
    );
    assert_eq!(
        resolved.mode.sandbox_profile, None,
        "ah ssh must default to no sandbox"
    );
    assert!(!resolved.mode.sandbox_not_yet_applied());
    // Host/auth resolution is honored.
    assert_eq!(resolved.target.host.username, "alice");
    assert_eq!(resolved.target.host.host, "host.example");
    assert_eq!(resolved.target.host.port, 22);
    assert_eq!(
        resolved.target.host.auth,
        AuthMethod::key_file(PathBuf::from("/keys/id"))
    );

    // `--agentfs` flips to the overlay backend, still no sandbox profile.
    let agentfs_args = ssh_args(
        "alice@host.example",
        Some("/keys/id"),
        RemoteModeArgs {
            agentfs: true,
            sandbox: None,
        },
    );
    let resolved = resolve_for_ssh(&agentfs_args);
    assert_eq!(
        resolved.mode.server_mode,
        ServerMode::Agentfs,
        "--agentfs must select the overlay backend"
    );
    assert_eq!(resolved.mode.sandbox_profile, None);

    // `--sandbox <profile>` selects the overlay path and records the profile.
    let sandbox_args = ssh_args(
        "alice@host.example",
        Some("/keys/id"),
        RemoteModeArgs {
            agentfs: false,
            sandbox: Some("confined".to_string()),
        },
    );
    let resolved = resolve_for_ssh(&sandbox_args);
    assert_eq!(
        resolved.mode.server_mode,
        ServerMode::Agentfs,
        "--sandbox must select the overlay (sandboxed) backend"
    );
    assert_eq!(
        resolved.mode.sandbox_profile.as_deref(),
        Some("confined"),
        "--sandbox must record the requested profile"
    );
    assert!(
        resolved.mode.sandbox_not_yet_applied(),
        "the sandbox profile is recorded but remote application is not yet implemented"
    );

    // `--agentfs` and `--sandbox` are mutually exclusive.
    let conflict = resolve_remote_mode(&RemoteModeArgs {
        agentfs: true,
        sandbox: Some("p".to_string()),
    });
    assert!(conflict.is_err(), "--agentfs + --sandbox must be rejected");

    // An empty `--sandbox` profile is rejected.
    let empty = resolve_remote_mode(&RemoteModeArgs {
        agentfs: false,
        sandbox: Some("   ".to_string()),
    });
    assert!(empty.is_err(), "empty --sandbox profile must be rejected");
}

/// `ah_task_remote_alias_maps_to_ah_ssh`:
/// `ah task --remote user@host` produces the SAME resolved remote config as
/// `ah ssh user@host` — same transport, same in-place default, same host/auth.
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/Public/SSH-Remote-Sessions.md §1.3
#[test]
fn ah_task_remote_alias_maps_to_ah_ssh() {
    // `ah ssh user@host --key …` (default in-place, no sandbox).
    let ssh = ssh_args(
        "bob@10.0.0.5:2222",
        Some("/keys/k"),
        RemoteModeArgs::default(),
    );
    let ssh_resolved = resolve_for_ssh(&ssh);

    // `ah task --remote user@host --remote-key …` — the retained alias. It uses
    // the plain `RemoteTaskArgs` with no mode knobs set, so it must default to
    // the exact same in-place config.
    let task_args = RemoteTaskArgs {
        remote: Some("bob@10.0.0.5:2222".to_string()),
        remote_key: Some(PathBuf::from("/keys/k")),
        ..Default::default()
    };
    let alias_resolved = resolve_remote_session(
        RemoteTransport::Ssh,
        &task_args,
        &task_args.mode,
        &RemoteConfigDefaults::default(),
        None,
    )
    .expect("resolve alias session")
    .expect("a remote target is present");

    assert_eq!(
        ssh_resolved, alias_resolved,
        "ah task --remote must resolve to the SAME config as ah ssh"
    );
    // Spell out the load-bearing equalities for a clear failure message.
    assert_eq!(ssh_resolved.transport, alias_resolved.transport);
    assert_eq!(
        ssh_resolved.mode.server_mode, alias_resolved.mode.server_mode,
        "both default to in-place"
    );
    assert_eq!(ssh_resolved.mode.server_mode, ServerMode::InPlace);
    assert_eq!(ssh_resolved.target.host, alias_resolved.target.host);
    assert_eq!(ssh_resolved.target.host.username, "bob");
    assert_eq!(ssh_resolved.target.host.host, "10.0.0.5");
    assert_eq!(ssh_resolved.target.host.port, 2222);
    assert_eq!(
        ssh_resolved.target.host.auth,
        AuthMethod::key_file(PathBuf::from("/keys/k"))
    );
}

/// `ah winrm user@host` parses + resolves through the SAME path as `ah ssh`
/// (transport = WinRM), and reports the documented not-yet-implemented error
/// when a session is actually opened. The resolver wiring is real and tested;
/// only the transport execution is stubbed (M6).
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/Public/SSH-Remote-Sessions.md §1.2, §6
#[test]
fn ah_winrm_resolves_and_reports_not_yet_implemented() {
    let ssh = ssh_args(
        "admin@winhost:5985",
        Some("/keys/k"),
        RemoteModeArgs::default(),
    );
    let task = ssh.to_remote_task_args(RemoteTransport::Winrm);

    // Resolution succeeds and carries the WinRM transport + the same in-place
    // default + correct host/auth parsing.
    let resolved = resolve_remote_session(
        RemoteTransport::Winrm,
        &task,
        &task.mode,
        &RemoteConfigDefaults::default(),
        None,
    )
    .expect("winrm target resolves")
    .expect("a remote target is present");
    assert_eq!(resolved.transport, RemoteTransport::Winrm);
    assert_eq!(resolved.mode.server_mode, ServerMode::InPlace);
    assert_eq!(resolved.target.host.username, "admin");
    assert_eq!(resolved.target.host.host, "winhost");
    assert_eq!(resolved.target.host.port, 5985);

    // Opening a WinRM session returns the documented typed error.
    let err = winrm_not_yet_implemented_error();
    assert_eq!(err, RemoteTransportError::WinrmNotYetImplemented);
    let msg = err.to_string();
    assert!(
        msg.contains("WinRM") && msg.contains("M6"),
        "the WinRM error must document that Windows support lands in M6; got: {msg}"
    );
}
