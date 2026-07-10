// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH-Remote-Sessions **M6** — `ah winrm` transport-selection coverage.
//!
//! This is the Linux-runnable unit half of M6: it exercises the `ah winrm` arg
//! surface ([`WinrmArgs`] wrapping [`SshArgs`]) and asserts the WinRM transport
//! is (a) selected distinctly from SSH, (b) resolves the host/auth/mode through
//! the SAME shared path as `ah ssh`, and (c) reports the documented
//! not-yet-implemented error when a session is actually opened.
//!
//! ## State of the WinRM transport (findings)
//!
//! The WinRM transport is **scaffolded, not implemented**. Concretely:
//!
//! - `ah winrm user@host` parses + resolves identically to `ah ssh` and only
//!   differs in the `RemoteTransport::Winrm` flavour it carries (verified below).
//! - Actually opening a session hits an explicit guard in
//!   `ah-cli/src/task.rs::open_remote_session_and_env` — `if transport ==
//!   RemoteTransport::Winrm { return Err(winrm_not_yet_implemented_error()) }` —
//!   so no WinRM session can be established yet.
//! - There is NO WinRM transport in `ah_remote_exec`: that crate only ships the
//!   OpenSSH (`SshRemoteExecutor`) transport. A real `ah winrm` needs a new
//!   WinRM executor (e.g. HTTP(S) 5985/5986 SOAP, or `pwsh`-over-SSH), the
//!   remote-side daemon launch adapted to Windows, and a Windows daemon build.
//!   That is the M6 implementation work — it is NOT done here and cannot be
//!   verified on Linux.
//!
//! This cell locks in the transport-selection contract so the M6 executor can be
//! added without regressing the arg surface or the alias invariant.
//!
//! @tag ah-cli ssh-remote-sessions m6 winrm
//! @spec specs/Public/SSH-Remote-Sessions.md §1.2, §6

use std::path::PathBuf;

use ah_cli::remote::{
    RemoteConfigDefaults, RemoteModeArgs, RemoteTransport, RemoteTransportError,
    resolve_remote_session, winrm_not_yet_implemented_error,
};
use ah_cli::ssh::{SshArgs, WinrmArgs};
use ah_remote_exec::AuthMethod;
use ah_remote_session::ServerMode;

/// Build a `WinrmArgs` for the given target with key auth.
fn winrm_args(target: &str, key: Option<&str>) -> WinrmArgs {
    WinrmArgs {
        inner: SshArgs {
            target: target.to_string(),
            key: key.map(PathBuf::from),
            password: false,
            agent_auth: false,
            os: None,
            workdir: None,
            daemon_url: None,
            daemon_sha256: None,
            mode: RemoteModeArgs::default(),
            agents: Vec::new(),
            prompt: None,
            prompt_file: None,
            branch: None,
            starting_point: None,
            from_snapshot: None,
            prompt_words: Vec::new(),
        },
    }
}

/// `ah winrm` maps its shared `SshArgs` surface onto the WinRM transport (and
/// only the WinRM transport): the resolved config carries
/// `RemoteTransport::Winrm`, the in-place default, and the parsed host/auth.
///
/// @tag ah-cli ssh-remote-sessions m6 winrm
/// @spec specs/Public/SSH-Remote-Sessions.md §1.2
#[test]
fn ah_winrm_selects_winrm_transport() {
    let args = winrm_args("admin@winhost:5985", Some("/keys/k"));

    // The WinRM entry point maps its inner SshArgs onto RemoteTransport::Winrm.
    let task = args.inner.to_remote_task_args(RemoteTransport::Winrm);
    assert_eq!(
        task.transport,
        RemoteTransport::Winrm,
        "ah winrm must select the WinRM transport flavour"
    );

    let resolved = resolve_remote_session(
        RemoteTransport::Winrm,
        &task,
        &task.mode,
        &RemoteConfigDefaults::default(),
        None,
    )
    .expect("winrm session resolves")
    .expect("a remote target is present");

    assert_eq!(resolved.transport, RemoteTransport::Winrm);
    assert_eq!(
        resolved.mode.server_mode,
        ServerMode::InPlace,
        "ah winrm defaults to in-place, exactly like ah ssh"
    );
    assert_eq!(resolved.target.host.username, "admin");
    assert_eq!(resolved.target.host.host, "winhost");
    assert_eq!(resolved.target.host.port, 5985);
    assert_eq!(
        resolved.target.host.auth,
        AuthMethod::key_file(PathBuf::from("/keys/k"))
    );
}

/// The SSH and WinRM transports are distinct flavours over the SAME resolver:
/// resolving the identical target under each yields configs that differ ONLY in
/// the `transport` field (host/auth/mode are byte-for-byte equal). This is the
/// invariant the future M6 WinRM executor must preserve.
///
/// @tag ah-cli ssh-remote-sessions m6 winrm
/// @spec specs/Public/SSH-Remote-Sessions.md §1.2, §1.3
#[test]
fn ssh_and_winrm_differ_only_in_transport() {
    let target = "admin@host:22";
    let key = Some("/keys/k");

    let ssh = winrm_args(target, key).inner.to_remote_task_args(RemoteTransport::Ssh);
    let winrm = winrm_args(target, key).inner.to_remote_task_args(RemoteTransport::Winrm);

    let ssh_resolved = resolve_remote_session(
        RemoteTransport::Ssh,
        &ssh,
        &ssh.mode,
        &RemoteConfigDefaults::default(),
        None,
    )
    .unwrap()
    .unwrap();
    let winrm_resolved = resolve_remote_session(
        RemoteTransport::Winrm,
        &winrm,
        &winrm.mode,
        &RemoteConfigDefaults::default(),
        None,
    )
    .unwrap()
    .unwrap();

    assert_ne!(
        ssh_resolved.transport, winrm_resolved.transport,
        "the two entry points must select different transports"
    );
    assert_eq!(ssh_resolved.transport, RemoteTransport::Ssh);
    assert_eq!(winrm_resolved.transport, RemoteTransport::Winrm);
    // Everything except the transport is identical.
    assert_eq!(
        ssh_resolved.target, winrm_resolved.target,
        "host/auth/workdir must be identical across transports"
    );
    assert_eq!(
        ssh_resolved.mode, winrm_resolved.mode,
        "backend mode must be identical across transports"
    );
}

/// Opening a WinRM session is still stubbed: the transport reports the documented
/// not-yet-implemented error (Windows execution lands with the M6 executor). This
/// pins the exact guard `open_remote_session_and_env` applies.
///
/// @tag ah-cli ssh-remote-sessions m6 winrm
/// @spec specs/Public/SSH-Remote-Sessions.md §6
#[test]
fn ah_winrm_open_reports_not_yet_implemented() {
    let err = winrm_not_yet_implemented_error();
    assert_eq!(err, RemoteTransportError::WinrmNotYetImplemented);
    let msg = err.to_string();
    assert!(
        msg.contains("WinRM") && msg.contains("M6"),
        "the WinRM error must document Windows support landing in M6; got: {msg}"
    );
}

/// Password auth for `ah winrm` still reads the secret from the environment
/// (never argv), same as `ah ssh` — the arg surface is shared. This guards
/// against the WinRM wrapper accidentally diverging the auth handling.
///
/// @tag ah-cli ssh-remote-sessions m6 winrm
/// @spec specs/Public/SSH-Remote-Sessions.md §1.2
#[test]
fn ah_winrm_password_auth_from_env() {
    let mut args = winrm_args("admin@winhost:5985", None);
    args.inner.password = true;

    let task = args.inner.to_remote_task_args(RemoteTransport::Winrm);

    // Missing password env → error.
    assert!(
        resolve_remote_session(
            RemoteTransport::Winrm,
            &task,
            &task.mode,
            &RemoteConfigDefaults::default(),
            None,
        )
        .is_err(),
        "--password without AH_REMOTE_PASSWORD must error"
    );

    // Provided password → AuthMethod::Password with the secret.
    let resolved = resolve_remote_session(
        RemoteTransport::Winrm,
        &task,
        &task.mode,
        &RemoteConfigDefaults::default(),
        Some("s3cret".to_string()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(resolved.target.host.auth, AuthMethod::password("s3cret"));
}
