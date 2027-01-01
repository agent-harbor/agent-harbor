// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH-Remote-Sessions M10 verification: the `ah ssh` / `ah winrm` rebrand + the
//! in-place-default / `--agentharborfs` / `--sandbox` mode knobs, and the
//! `ah task --remote` alias mapping to the same resolved config as `ah ssh`.
//!
//! Most are resolver-layer tests (no real SSH): they assert on the *resolved*
//! remote session config (transport + host/auth + backend [`ServerMode`]),
//! which is the single value both `ah ssh` and the `ah task --remote` alias
//! funnel through. The tests of the sandbox refusal run the built `ah`, which
//! must refuse before it contacts the host, so they need no SSH server either.
//!
//! @tag ah-cli ssh-remote-sessions m10
//! @spec specs/SSH-Remote-Sessions.md §1.2, §1.3, §3
//!
//! Every test runs on the stack `ah` parses its command line on
//! ([`ah_cli::on_ah_main_stack`]): building the whole `ah` command tree in a
//! debug build takes about 1.5 MiB of stack, at the edge of a test thread's
//! 2 MiB, and these tests used to overflow it.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use ah_cli::remote::{
    AH_RECORD_REMOTE_STARTING_POINT_ENV, RemoteConfigDefaults, RemoteModeArgs,
    RemoteStartingPointError, RemoteStartingPointSelector, RemoteTaskArgs, RemoteTransport,
    RemoteTransportError, ResolvedRemoteSession, resolve_remote_mode, resolve_remote_session,
    validate_remote_starting_point_behavior, winrm_not_yet_implemented_error,
};
use ah_cli::ssh::SshArgs;
use ah_cli::task::TaskCommands;
use ah_cli::{Cli, Commands};
use ah_domain_types::starting_point::{StartingPointId, StartingPointMode};
use ah_process_output::ReliableOutput as _;
use ah_remote_exec::AuthMethod;
use ah_remote_session::ServerMode;
use clap::{CommandFactory, Parser};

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
        starting_point: None,
        from_snapshot: None,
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
/// `ah ssh user@host` resolves to in-place mode with no sandbox; `--agentharborfs`
/// flips to the overlay backend; `--sandbox <profile>` selects the overlay path
/// AND records the profile.
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/SSH-Remote-Sessions.md §1.1, §1.3, §3
#[test]
fn ah_ssh_command_defaults_to_inplace_no_sandbox() {
    ah_cli::on_ah_main_stack(ah_ssh_command_defaults_to_inplace_no_sandbox_body)
}

fn ah_ssh_command_defaults_to_inplace_no_sandbox_body() {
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

    // `--agentharborfs` flips to the overlay backend, still no sandbox profile.
    let agentharborfs_args = ssh_args(
        "alice@host.example",
        Some("/keys/id"),
        RemoteModeArgs {
            agentharborfs: true,
            ..Default::default()
        },
    );
    let resolved = resolve_for_ssh(&agentharborfs_args);
    assert_eq!(
        resolved.mode.server_mode,
        ServerMode::AgentHarborFs,
        "--agentharborfs must select the overlay backend"
    );
    assert_eq!(resolved.mode.sandbox_profile, None);

    // `--sandbox <profile>` selects the overlay path and records the profile.
    let sandbox_args = ssh_args(
        "alice@host.example",
        Some("/keys/id"),
        RemoteModeArgs {
            agentharborfs: false,
            sandbox_selection: ah_cli::sandbox_selection::SandboxSelectionArgs {
                sandbox: Some("confined".to_string()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let resolved = resolve_for_ssh(&sandbox_args);
    assert_eq!(
        resolved.mode.server_mode,
        ServerMode::AgentHarborFs,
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

    // `--agentharborfs` and `--sandbox` are mutually exclusive.
    let conflict = resolve_remote_mode(&RemoteModeArgs {
        agentharborfs: true,
        sandbox_selection: ah_cli::sandbox_selection::SandboxSelectionArgs {
            sandbox: Some("p".to_string()),
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(
        conflict.is_err(),
        "--agentharborfs + --sandbox must be rejected"
    );

    // An empty `--sandbox` profile is rejected.
    let empty = resolve_remote_mode(&RemoteModeArgs {
        agentharborfs: false,
        sandbox_selection: ah_cli::sandbox_selection::SandboxSelectionArgs {
            sandbox: Some("   ".to_string()),
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(empty.is_err(), "empty --sandbox profile must be rejected");
}

/// `ah_task_remote_alias_maps_to_ah_ssh`:
/// `ah task --remote user@host` produces the SAME resolved remote config as
/// `ah ssh user@host` — same transport, same in-place default, same host/auth.
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/SSH-Remote-Sessions.md §1.3
#[test]
fn ah_task_remote_alias_maps_to_ah_ssh() {
    ah_cli::on_ah_main_stack(ah_task_remote_alias_maps_to_ah_ssh_body)
}

fn ah_task_remote_alias_maps_to_ah_ssh_body() {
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
/// @spec specs/SSH-Remote-Sessions.md §1.2, §6
#[test]
fn ah_winrm_resolves_and_reports_not_yet_implemented() {
    ah_cli::on_ah_main_stack(ah_winrm_resolves_and_reports_not_yet_implemented_body)
}

fn ah_winrm_resolves_and_reports_not_yet_implemented_body() {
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

fn validate_remote_starting_point_for_args(
    task: &RemoteTaskArgs,
    starting_point: &Option<StartingPointMode>,
    from_snapshot: &Option<String>,
) -> Result<ah_cli::remote::RemoteStartingPointMetadata, RemoteStartingPointError> {
    let resolved = resolve_remote_session(
        task.transport,
        task,
        &task.mode,
        &RemoteConfigDefaults::default(),
        None,
    )
    .expect("remote target resolves")
    .expect("a remote target is present");
    validate_remote_starting_point_behavior(&resolved, from_snapshot, starting_point)
}

#[test]
fn test_remote_inplace_rejects_managed_starting_point_selector() {
    ah_cli::on_ah_main_stack(test_remote_inplace_rejects_managed_starting_point_selector_body)
}

fn test_remote_inplace_rejects_managed_starting_point_selector_body() {
    let mut ssh = ssh_args(
        "alice@host.example",
        Some("/keys/id"),
        RemoteModeArgs::default(),
    );
    ssh.starting_point = Some(StartingPointMode::Clean);
    let ssh_task = ssh.to_remote_task_args(RemoteTransport::Ssh);
    let ssh_err =
        validate_remote_starting_point_for_args(&ssh_task, &ssh.starting_point, &ssh.from_snapshot)
            .expect_err("ah ssh in-place must reject managed starting-point selectors");
    assert_eq!(
        ssh_err,
        RemoteStartingPointError::InPlaceManagedSelector {
            selector: RemoteStartingPointSelector::StartingPoint(StartingPointMode::Clean)
        }
    );
    let ssh_msg = ssh_err.to_string();
    assert!(
        ssh_msg.contains("existing remote workdir")
            && ssh_msg.contains("does not support managed starting-point selectors"),
        "in-place error must describe the remote workdir boundary; got: {ssh_msg}"
    );

    let cli = Cli::try_parse_from([
        "ah",
        "task",
        "create",
        "--remote",
        "bob@host.example",
        "--starting-point",
        "dirty",
        "--prompt",
        "fix it",
    ])
    .expect("ah task --remote --starting-point should parse before shared validation");
    let Commands::Task { subcommand } = cli.command.expect("task command parsed") else {
        panic!("expected task command");
    };
    let TaskCommands::Create(task_args) = subcommand else {
        panic!("expected task create command");
    };
    let task_err = validate_remote_starting_point_for_args(
        &task_args.remote,
        &task_args.starting_point,
        &task_args.from_snapshot,
    )
    .expect_err("ah task --remote in-place must reject managed selectors");
    assert_eq!(
        task_err,
        RemoteStartingPointError::InPlaceManagedSelector {
            selector: RemoteStartingPointSelector::StartingPoint(StartingPointMode::Dirty)
        },
        "ah task --remote must use the same in-place selector rejection as ah ssh"
    );

    let snap_args = RemoteTaskArgs {
        remote: Some("carol@host.example".to_string()),
        ..Default::default()
    };
    let snap_err =
        validate_remote_starting_point_for_args(&snap_args, &None, &Some("snap-123".to_string()))
            .expect_err("--from-snapshot is also a managed selector in remote in-place mode");
    assert_eq!(
        snap_err,
        RemoteStartingPointError::InPlaceManagedSelector {
            selector: RemoteStartingPointSelector::FromSnapshot("snap-123".to_string())
        }
    );
}

#[test]
fn test_remote_agentharborfs_starting_point_selector_is_explicit() {
    ah_cli::on_ah_main_stack(test_remote_agentharborfs_starting_point_selector_is_explicit_body)
}

fn test_remote_agentharborfs_starting_point_selector_is_explicit_body() {
    let agentharborfs_task = RemoteTaskArgs {
        remote: Some("alice@host.example".to_string()),
        mode: RemoteModeArgs {
            agentharborfs: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let metadata = validate_remote_starting_point_for_args(&agentharborfs_task, &None, &None)
        .expect("remote AgentHarborFS without a managed selector is allowed");
    assert_eq!(metadata.transport, "ssh");
    assert_eq!(metadata.mode, "agentharborfs");
    assert_eq!(metadata.server_mode, "agentharborfs");
    assert!(!metadata.starting_point.managed);
    assert_eq!(
        metadata.starting_point.behavior, "overlay-no-managed-starting-point",
        "remote overlay without a selector must be explicit metadata, not a silent managed default"
    );

    let agentharborfs_err = validate_remote_starting_point_for_args(
        &agentharborfs_task,
        &Some(StartingPointMode::Specific(StartingPointId::new(
            "sp-remote",
        ))),
        &None,
    )
    .expect_err("remote AgentHarborFS selectors are explicitly deferred");
    assert_eq!(
        agentharborfs_err,
        RemoteStartingPointError::AgentHarborFsSelectorDeferred {
            selector: RemoteStartingPointSelector::StartingPoint(StartingPointMode::Specific(
                StartingPointId::new("sp-remote")
            )),
            mode: "agentharborfs".to_string(),
        }
    );
    let agentharborfs_msg = agentharborfs_err.to_string();
    assert!(
        agentharborfs_msg.contains("omit the selector for now")
            && agentharborfs_msg.contains("remote AgentHarborFS provider support is wired"),
        "deferred AgentHarborFS error must include remediation; got: {agentharborfs_msg}"
    );

    let sandbox_task = RemoteTaskArgs {
        remote: Some("alice@host.example".to_string()),
        mode: RemoteModeArgs {
            agentharborfs: false,
            sandbox_selection: ah_cli::sandbox_selection::SandboxSelectionArgs {
                sandbox: Some("confined".to_string()),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let sandbox_metadata = validate_remote_starting_point_for_args(&sandbox_task, &None, &None)
        .expect("remote sandbox without a managed selector is allowed as overlay metadata");
    assert_eq!(sandbox_metadata.mode, "sandbox");
    assert_eq!(sandbox_metadata.server_mode, "agentharborfs");
    assert_eq!(
        sandbox_metadata.sandbox_profile.as_deref(),
        Some("confined")
    );

    let sandbox_err = validate_remote_starting_point_for_args(
        &sandbox_task,
        &None,
        &Some("snap-456".to_string()),
    )
    .expect_err(
        "remote sandbox selectors are explicitly deferred with AgentHarborFS provider support",
    );
    assert_eq!(
        sandbox_err,
        RemoteStartingPointError::AgentHarborFsSelectorDeferred {
            selector: RemoteStartingPointSelector::FromSnapshot("snap-456".to_string()),
            mode: "sandbox".to_string(),
        }
    );
}

#[test]
fn test_remote_session_metadata_records_starting_point_mode() {
    ah_cli::on_ah_main_stack(test_remote_session_metadata_records_starting_point_mode_body)
}

fn test_remote_session_metadata_records_starting_point_mode_body() {
    let agentharborfs_task = RemoteTaskArgs {
        remote: Some("alice@host.example".to_string()),
        mode: RemoteModeArgs {
            agentharborfs: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let metadata = validate_remote_starting_point_for_args(&agentharborfs_task, &None, &None)
        .expect("accepted remote AgentHarborFS no-selector launch should produce metadata");
    let value = metadata.to_record_env_value().expect("metadata env payload should serialize");
    let parsed: serde_json::Value =
        serde_json::from_str(&value).expect("metadata env payload must be valid JSON");

    assert_eq!(
        AH_RECORD_REMOTE_STARTING_POINT_ENV,
        "AH_RECORD_REMOTE_STARTING_POINT"
    );
    assert_eq!(parsed["transport"].as_str(), Some("ssh"));
    assert_eq!(parsed["mode"].as_str(), Some("agentharborfs"));
    assert_eq!(parsed["server_mode"].as_str(), Some("agentharborfs"));
    assert_eq!(parsed["starting_point"]["managed"].as_bool(), Some(false));
    assert_eq!(
        parsed["starting_point"]["behavior"].as_str(),
        Some("overlay-no-managed-starting-point")
    );
    assert!(
        parsed.get("host").is_none() && parsed.get("auth").is_none(),
        "remote starting-point metadata must not include target/auth material: {parsed}"
    );
}

#[test]
fn ah_ssh_winrm_help_and_parsing_expose_starting_point_flags() {
    ah_cli::on_ah_main_stack(ah_ssh_winrm_help_and_parsing_expose_starting_point_flags_body)
}

fn ah_ssh_winrm_help_and_parsing_expose_starting_point_flags_body() {
    let mut command = Cli::command();
    let ssh_help = command
        .find_subcommand_mut("ssh")
        .expect("ssh subcommand exists")
        .render_long_help()
        .to_string();
    assert!(
        ssh_help.contains("--starting-point <MODE|ID>")
            && ssh_help.contains("--from-snapshot <ID>"),
        "ah ssh help must expose remote starting-point boundary flags; help:\n{ssh_help}"
    );

    let mut command = Cli::command();
    let winrm_help = command
        .find_subcommand_mut("winrm")
        .expect("winrm subcommand exists")
        .render_long_help()
        .to_string();
    assert!(
        winrm_help.contains("--starting-point <MODE|ID>")
            && winrm_help.contains("--from-snapshot <ID>"),
        "ah winrm help must expose remote starting-point boundary flags; help:\n{winrm_help}"
    );

    let parsed_ssh = Cli::try_parse_from([
        "ah",
        "ssh",
        "alice@host.example",
        "--starting-point",
        "clean",
        "--",
        "fix it",
    ])
    .expect("ah ssh --starting-point should parse");
    let Commands::Ssh(ssh) = parsed_ssh.command.expect("ssh command parsed") else {
        panic!("expected ssh command");
    };
    assert_eq!(ssh.starting_point, Some(StartingPointMode::Clean));
    assert_eq!(ssh.prompt_words, vec!["fix it".to_string()]);

    let parsed_winrm = Cli::try_parse_from([
        "ah",
        "winrm",
        "admin@winhost",
        "--from-snapshot",
        "snap-win",
    ])
    .expect("ah winrm --from-snapshot should parse");
    let Commands::Winrm(winrm) = parsed_winrm.command.expect("winrm command parsed") else {
        panic!("expected winrm command");
    };
    assert_eq!(winrm.inner.from_snapshot.as_deref(), Some("snap-win"));
}

/// A repository and an `ah` whose home, configuration and data are its own.
///
/// Every launch names a prompt file that does not exist. `ah` reads the
/// prompt after it has resolved the remote session and before it opens it, so
/// a launch that nothing refuses ends with [`Launch::MISSING_PROMPT`], and no
/// test here contacts a host or starts an agent.
struct Launch {
    root: tempfile::TempDir,
}

impl Launch {
    const MISSING_PROMPT: &str = "Failed to read prompt file";
    const HOST: &str = "nobody@127.0.0.1:1";

    fn new() -> Self {
        let world = Self {
            root: tempfile::tempdir().unwrap(),
        };
        for dir in ["home/ah", "repo", "managed"] {
            std::fs::create_dir_all(world.path(dir)).unwrap();
        }
        world.git(&["init", "-q", "-b", "main"]);
        world.git(&["commit", "-q", "--allow-empty", "-m", "initial"]);
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=tester@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(["-c", "gpg.program=/nonexistent"])
            .args(args)
            .current_dir(self.path("repo"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// The user's own configuration file.
    fn configure(&self, toml: &str) {
        std::fs::write(self.path("home/ah/config.toml"), toml).unwrap();
    }

    /// `ah <args>` in the repository, with only the environment given here.
    fn ah(&self, args: &[&str]) -> Output {
        let home = self.path("home");
        Command::new(env!("CARGO_BIN_EXE_ah"))
            .args(args)
            .arg("--prompt-file")
            .arg(self.path("no-such-prompt"))
            .current_dir(self.path("repo"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("AH_HOME", home.join("ah"))
            // This computer's own settings are not read: the marker leaves
            // out its system file, and the managed file is not there.
            .env("AH_TEST_HARNESS", "1")
            .env("AH_MANAGED_CONFIG", self.path("managed/config.toml"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("RUST_LOG", "off")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run ah")
    }

    /// `ah <args>` is refused, naming the profile and `place` (where the session
    /// would run), before it reads the prompt.
    fn assert_refused(&self, args: &[&str], place: &str) {
        let out = self.ah(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains(Self::MISSING_PROMPT),
            "ah {args:?} went on without the sandbox it was asked for:\n{stderr}"
        );
        assert_eq!(out.status.code(), Some(2), "ah {args:?}:\n{stderr}");
        for needle in ["sandbox_field_not_enforced", "[profile local]", place] {
            assert!(
                stderr.contains(needle),
                "ah {args:?} must say {needle:?}:\n{stderr}"
            );
        }
    }

    /// `ah <args>` gets as far as reading its prompt.
    fn assert_goes_on(&self, args: &[&str]) {
        let out = self.ah(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(Self::MISSING_PROMPT),
            "ah {args:?} must not be refused:\n{stderr}"
        );
    }
}

/// No remote can apply a sandbox profile yet, so `ah ssh` and `ah winrm`
/// refuse every spelling of the request (`specs/CLI/task.md`, "Mode knobs").
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/CLI/task.md
#[test]
fn ah_ssh_refuses_a_sandbox_the_remote_cannot_apply() {
    let launch = Launch::new();
    for flags in [
        &["--sandbox", "local"][..],
        &["--sandbox=local"],
        &["--sandbox"],
        &["--sandbox-profile", "local"],
        &["--sandbox-type", "local"],
    ] {
        for command in ["ssh", "winrm"] {
            let mut args = vec![command, Launch::HOST, "--branch", "work"];
            args.extend(flags);
            launch.assert_refused(&args, "remote session");
        }
    }
}

/// `ah task --remote` is an alias of `ah ssh`, so it refuses the same request,
/// also when the host comes from the configuration.
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/CLI/task.md
#[test]
fn ah_task_refuses_a_sandbox_the_remote_cannot_apply() {
    let launch = Launch::new();
    let task = ["task", "create", "work", "--sandbox", "local"];
    launch.assert_refused(
        &[&task[..], &["--remote", Launch::HOST]].concat(),
        "remote session",
    );

    // The same command without a remote host is a local task.
    launch.assert_goes_on(&task);
    launch.configure(&format!("[remote]\ntarget = \"{}\"\n", Launch::HOST));
    launch.assert_refused(&task, "remote session");
}

/// The refusal answers only a request for a sandbox.
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/CLI/task.md
#[test]
fn a_remote_launch_that_asks_for_no_sandbox_goes_on() {
    let launch = Launch::new();
    for flags in [
        &[][..],
        &["--agentharborfs"],
        &["--no-sandbox"],
        &["--sandbox", "none"],
        &["--sandbox-profile", "disabled"],
    ] {
        let mut args = vec!["ssh", Launch::HOST, "--branch", "work"];
        args.extend(flags);
        launch.assert_goes_on(&args);
    }
    launch.assert_goes_on(&["task", "create", "work", "--remote", Launch::HOST]);

    // Printing the spec launches nothing, so there is nothing to refuse.
    let printed = launch.ah(&["ssh", Launch::HOST, "--sandbox", "--print-sandbox-spec"]);
    assert!(
        printed.status.success(),
        "{}",
        String::from_utf8_lossy(&printed.stderr)
    );
}

/// A server is not told the sandbox of a task yet, so a task for one refuses a
/// selection and an override, whether it runs now or on a schedule. Without a
/// request it goes on.
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/CLI/sandbox.md
#[test]
fn a_task_for_a_server_refuses_a_sandbox_the_server_is_not_told() {
    let launch = Launch::new();
    let task = ["task", "create", "work"];
    for server in [
        ["--remote-server", "http://127.0.0.1:1"],
        ["--execution", "server"],
        ["--schedule", "every:3600"],
    ] {
        for request in [["--sandbox", "local"], ["--allow-network", "no"]] {
            launch.assert_refused(&[&task[..], &server, &request].concat(), "a server");
        }
        launch.assert_goes_on(&[&task[..], &server].concat());
        launch.assert_goes_on(&[&task[..], &server, &["--no-sandbox"]].concat());
        // An override of no sandbox asks for nothing.
        let none = ["--no-sandbox", "--blacklist", "/srv/place"];
        launch.assert_goes_on(&[&task[..], &server, &none].concat());
    }
    // A task that starts from a snapshot is no exception.
    let fork = ["--from-snapshot", "s1", "--sandbox", "local"];
    launch.assert_refused(
        &[&task[..], &["--execution", "server"], &fork].concat(),
        "a server",
    );
    launch.configure("remote-server = \"http://127.0.0.1:1\"\n");
    launch.assert_refused(&[&task[..], &["--sandbox", "local"]].concat(), "a server");
}

/// `--sandbox none` and `--sandbox=disabled` ask for no sandbox, as
/// `--no-sandbox` does, so the session is in place and not recorded as
/// `sandbox`.
///
/// @tag ah-cli ssh-remote-sessions m10
/// @spec specs/CLI/sandbox.md
#[test]
fn asking_for_no_sandbox_keeps_the_remote_session_in_place() {
    for name in ["none", "disabled"] {
        let mode = resolve_remote_mode(&RemoteModeArgs {
            sandbox_selection: ah_cli::sandbox_selection::SandboxSelectionArgs {
                sandbox: Some(name.to_string()),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("a request for no sandbox resolves");
        assert_eq!(mode.server_mode, ServerMode::InPlace, "--sandbox {name}");
        assert_eq!(mode.sandbox_profile, None, "--sandbox {name}");
    }
}
