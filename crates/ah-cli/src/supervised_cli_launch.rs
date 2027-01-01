// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A supervised direct launch (`ah <agent> --supervised`, or
//! `supervision.launch = true`): the front-end asks the daemon to launch the
//! session and then becomes its viewer (Agent Session Supervision §3.2,
//! operator decisions 2026-11-25 and 2026-11-26).
//!
//! 1. The daemon is reached, or started, through the existing
//!    auto-daemonization, with the strict recipe a launcher uses: a live
//!    daemon of another build that may be replaced is replaced by one of this
//!    build ([`crate::rest_cli::strict_local_daemon_ensure_options`]).
//! 2. The launch is asked for over the control socket
//!    (`ah_server::supervised_launch::launch_supervised_session_on_stream`),
//!    under one `control_command_id` for this launch, kept across the one
//!    retry a failed connection gets.
//! 3. A daemon that still cannot decode the request (one this client may not
//!    replace, such as the host's current build when this `ah` is older)
//!    means the supervised launch is impossible: it is refused with a clear
//!    message, and never falls back to an unsupervised launch (decision (d)).
//! 4. Once the daemon answers that the agent is live, this process becomes the
//!    session's viewer (`ah session attach --launched <id>`); with `--detach`
//!    it prints the session id and exits.
//!
//! Only the options a supervised launch can carry to the daemon are accepted;
//! any other is refused, never silently dropped. The sandbox the launch
//! resolved is carried, or the launch is refused ([`sandbox`]). On a platform where the
//! daemon cannot verify the agent's identity (macOS and Windows until M4m and
//! M4w) there is no supervised launch: the request is refused here, and
//! launches without it are unchanged.

use anyhow::{Context as _, Result, bail};

use crate::agent_launchers::AgentLaunch;

#[path = "supervised_cli_launch_sandbox.rs"]
mod sandbox;

/// `supervision.launch`: launch direct-launcher sessions through the daemon's
/// supervised launch (`specs/Configuration.md` § "`[supervision]` Section";
/// scope `task`, flag `--supervised`).
pub const KEY_LAUNCH: &str = "supervision.launch";

/// Whether this launch is to be supervised: `--supervised`, or the key set to
/// `true` in the configuration of the launch's working directory.
///
/// Never inside a recording: the agent command a runner records (its
/// `--no-record` re-exec) and a detached child are the launch itself, and
/// routing them to the daemon again would launch the session a second time.
///
/// # Errors
///
/// A configuration that cannot be loaded: whether the key is set is then
/// unknown, and reading it as unset would make an unsupervised launch the
/// user may have turned off. The launch path refuses such a configuration
/// anyway (its priority resolution loads the same one).
pub fn requested(launch: &AgentLaunch) -> Result<bool> {
    if launch.common.no_record || crate::detach::this_process_is_a_detached_child() {
        return Ok(false);
    }
    if launch.common.supervised {
        return Ok(true);
    }
    let cwd = launch.common.cwd.as_ref().and_then(|cwd| cwd.to_str());
    let config = crate::config::load_config(cwd, None, None)
        .with_context(|| format!("read `{KEY_LAUNCH}` from the configuration"))?;
    Ok(launch_key_set(&config.resolved_json))
}

/// Whether the resolved document `config` sets `supervision.launch = true`
/// (a boolean, or the string `ah config set` writes).
fn launch_key_set(config: &serde_json::Value) -> bool {
    match config.pointer("/supervision/launch") {
        Some(serde_json::Value::Bool(value)) => *value,
        Some(serde_json::Value::String(text)) => text.trim() == "true",
        _ => false,
    }
}

/// The REST spelling of a launcher's `--working-copy`, or why it cannot be
/// carried.
fn rest_working_copy(mode: ah_fs_snapshots::WorkingCopyMode) -> Result<&'static str> {
    use ah_fs_snapshots::WorkingCopyMode as Mode;
    Ok(match mode {
        Mode::InPlace => "in_place",
        Mode::Worktree => "git_worktree",
        Mode::CowOverlay => "overlay",
        Mode::Isolated => bail!(
            "--working-copy auto cannot be carried by a supervised launch yet; name \
             cow-overlay or worktree"
        ),
    })
}

/// The first option of `common` a supervised launch cannot carry to the
/// daemon yet, as its field and value, or `None`.
///
/// Every option is compared with its default, except those the request
/// carries (`--model`, `--cwd`, `--working-copy`, `--no-sandbox`,
/// `--supervised`, `--completion-criteria`) and `acp`, which the launcher sets itself for an empty
/// start. Comparing every other field, rather than listing the ones to
/// refuse, keeps an option added later from being dropped silently: a dropped
/// `--allowed-tools`, `--read-only-workspace` or `--secret-shield` would
/// launch the agent with more authority than it was asked to have.
fn uncarried_option(
    common: &crate::common_agent_flags::CommonAgentFlags,
) -> Result<Option<String>> {
    #[derive(clap::Parser)]
    struct Defaults {
        #[command(flatten)]
        common: crate::common_agent_flags::CommonAgentFlags,
    }
    let defaults = <Defaults as clap::Parser>::try_parse_from(["ah"])
        .context("the launcher's default options")?
        .common;
    let mut asked = common.clone();
    asked.model.clone_from(&defaults.model);
    asked.supervised = defaults.supervised;
    asked.completion_criteria.clone_from(&defaults.completion_criteria);
    asked.cwd.clone_from(&defaults.cwd);
    asked.working_copy = defaults.working_copy;
    asked.sandbox_selection.no_sandbox = defaults.sandbox_selection.no_sandbox;
    // Not an option: the spec `AgentLaunch::run` resolved from the selection
    // and override flags before it got here. The flags themselves are
    // compared with their defaults above and below.
    asked.resolved_sandbox.clone_from(&defaults.resolved_sandbox);
    asked.acp = defaults.acp;
    // Field by field, through `Debug`: the flags have no `PartialEq`, and a
    // differing line names the field.
    let asked = format!("{asked:#?}");
    let defaults = format!("{defaults:#?}");
    Ok(asked
        .lines()
        .zip(defaults.lines())
        .find(|(asked, default)| asked != default)
        .map(|(asked, _)| asked.trim().trim_end_matches(',').to_string()))
}

/// The settings a direct launch resolves from its configuration and
/// environment as well as from its flags, which a supervised launch does not
/// carry to the daemon yet, handled as the flags are: none is dropped
/// silently (Agent Session Supervision §3.2 "The CLI").
///
/// [`uncarried_option`] sees only the flags. The unsupervised launch also
/// resolves the session's consent to the Manager (`--auto-answer` >
/// `AH_AUTO_ANSWER` > `[manager] auto-answer`, with its timing;
/// `specs/Manager-Agent.md` FM-AREQ8) and its priority (`--priority` >
/// `AH_PRIORITY` > `[inbox] default-priority`) from the launch's own
/// configuration, which the daemon's task would not see:
///
/// - a configuration or environment that grants the Manager anything refuses
///   the launch, as `--auto-answer` does, since the session would otherwise
///   run without the question automation it was given;
/// - a priority set by a layer is warned about, not refused, as every launch
///   that cannot store its priority does
///   (`crate::session_priority::warn_if_priority_unstored`,
///   `specs/Inbox-Prioritization.md` § Session Priority, "Lifecycle"): the
///   session is created at the default level.
fn refuse_uncarried_resolved_settings(launch: &AgentLaunch) -> Result<()> {
    crate::shield_refusal::refuse_the_variable_for_the_daemon()?;
    let config = crate::config::load_config(
        launch.common.cwd.as_ref().and_then(|cwd| cwd.to_str()),
        None,
        None,
    )
    .context("read the launch's configuration")?;
    // The flags themselves were refused by `uncarried_option` when set, so
    // only the environment and the configuration can grant anything here.
    if let Some(manager) = crate::auto_answer::resolve_launch_manager_request(
        launch.common.auto_answer.clone(),
        launch.common.auto_answer_timing,
        launch.common.task_executor,
        &config,
    )? {
        let granted: Vec<String> =
            manager.auto_answer.iter().map(|category| format!("{category:?}")).collect();
        bail!(
            "a supervised launch cannot carry the Manager's auto-answer grant yet ({}, from \
             AH_AUTO_ANSWER or `[manager] auto-answer`); nothing was started. Launch without \
             --supervised, or without that setting",
            granted.join(", ")
        );
    }
    let priority = crate::session_priority::resolve_session_priority_with_source_from_config(
        launch.common.priority,
        &config,
    )?;
    crate::session_priority::warn_if_priority_unstored(
        &priority,
        "a supervised launch does not carry it to the daemon yet, so the session is created at \
         the default priority",
    );
    Ok(())
}

/// Launch `launch` through the daemon and become its viewer.
pub async fn run(launch: AgentLaunch) -> Result<()> {
    if !cfg!(target_os = "linux") {
        bail!(
            "a supervised launch is not available on this platform yet: the daemon cannot \
             verify the agent's process identity here (milestones M4m and M4w); launch \
             without --supervised"
        );
    }
    if !launch.extra_args.is_empty() {
        bail!("a supervised launch cannot carry arguments after `--` yet");
    }
    if launch.common.server_target().is_some() || launch.common.executor.is_some() {
        bail!("a supervised launch runs on this host; --server and --executor are refused");
    }
    if launch.common.account.is_some() {
        bail!("a supervised launch cannot carry --account yet");
    }
    if let Some(option) = uncarried_option(&launch.common)? {
        bail!(
            "a supervised launch cannot carry this option yet ({option}); nothing was \
             started. Launch without it, or without --supervised"
        );
    }
    refuse_uncarried_resolved_settings(&launch)?;
    // The sandbox the launch resolved from its flags, environment and
    // configuration (`AgentLaunch::run` resolves it first), carried to the
    // daemon's task or refused here, before anything starts: a profile the
    // configuration or `AH_SANDBOX_PROFILE` selects is never dropped.
    let resolved = launch
        .common
        .resolved_sandbox
        .as_ref()
        .context("the launch's sandbox was not resolved before the supervised launch")?;
    let task_sandbox = sandbox::task_sandbox(resolved, &crate::sandbox_selection::process_env)?;
    let prompt = match (&launch.prompt, &launch.prompt_file) {
        (Some(prompt), _) => prompt.clone(),
        (None, Some(file)) => std::fs::read_to_string(file)
            .with_context(|| format!("read the prompt file {}", file.display()))?,
        (None, None) => String::new(),
    };
    let workspace = match &launch.common.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::current_dir().context("resolve the working directory")?,
    };
    let mut task = ah_server::supervised_launch::direct_launch_task(
        launch.agent,
        launch.common.model.as_deref(),
        &prompt,
        &workspace,
        Some(rest_working_copy(launch.common.working_copy)?),
    )
    .map_err(anyhow::Error::msg)?;
    task.sandbox = task_sandbox;
    // The daemon's executor evaluates the criteria (TCC-AREQ1); read and
    // validated here, so a malformed file starts nothing.
    task.completion_criteria = launch
        .common
        .completion_criteria
        .as_deref()
        .map(crate::task::read_completion_criteria_file)
        .transpose()?;
    let request = ah_core::supervised_launch_wire::SupervisedLaunchRequest { task };
    let control_command_id = ah_server::supervised_launch::new_control_command_id();

    // One retry, under the same id: a launch the first attempt made is found,
    // not made twice. A connection closed without an answer is retried too,
    // since a daemon that was replaced or crashed during the launch closes it
    // the same way an older daemon does; only a second such answer, from the
    // daemon auto-daemonization left running, says the daemon predates the
    // request.
    let mut attempt = 0;
    let result = loop {
        attempt += 1;
        let options = crate::rest_cli::strict_local_daemon_ensure_options()?;
        let mut stream = ah_server::ensure_daemon_running(options)
            .await
            .context("reach or start the daemon for a supervised launch")?;
        match ah_server::supervised_launch::launch_supervised_session_on_stream(
            &mut stream,
            1,
            &control_command_id,
            &request,
        )
        .await
        {
            Ok(result) => break result,
            Err(error) if attempt < 2 => {
                tracing::warn!(%error, "retrying the supervised launch request");
            }
            Err(ah_server::supervised_launch::SupervisedLaunchClientError::DaemonPredatesSupervisedLaunch(why)) => {
                bail!(
                    "the supervised launch was refused: the running daemon cannot launch \
                     supervised sessions ({why}), and it could not be replaced by this build. \
                     No unsupervised launch was made instead"
                );
            }
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!(
                    "whether supervised launch {control_command_id} started a session is \
                     unknown; check `ah session list` before launching again"
                )));
            }
        }
    };
    let reply = match result {
        Ok(reply) => reply,
        Err(refusal) if refusal.started_nothing() => {
            bail!("the daemon refused the supervised launch: {refusal}")
        }
        Err(refusal) => bail!(
            "the supervised launch of session {} is ambiguous: {refusal}. Do not launch it \
             again; `ah session show` reports what reconciliation decides",
            refusal.session_id.as_deref().unwrap_or("(unknown)")
        ),
    };
    if launch.detach.detach {
        // A launching command prints its session's id to stdout, as a
        // detached launch does (`crate::detach`): it is the command's output.
        #[allow(clippy::disallowed_methods)]
        {
            println!("{}", reply.session_id);
        }
        return Ok(());
    }
    become_viewer(&reply.handle.attach_args)
}

/// Replace this process with `ah <attach_args>`, the session's viewer.
#[cfg(unix)]
fn become_viewer(attach_args: &[String]) -> Result<()> {
    use std::os::unix::process::CommandExt as _;
    let program = std::env::current_exe().context("resolve this executable")?;
    let error = std::process::Command::new(program).args(attach_args).exec();
    Err(anyhow::Error::new(error).context("could not start the session's viewer"))
}

#[cfg(not(unix))]
fn become_viewer(_attach_args: &[String]) -> Result<()> {
    bail!("a supervised launch is Linux-only")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launch_key_is_read_as_a_boolean() {
        assert!(launch_key_set(
            &serde_json::json!({ "supervision": { "launch": true } })
        ));
        assert!(launch_key_set(
            &serde_json::json!({ "supervision": { "launch": "true" } })
        ));
        assert!(!launch_key_set(
            &serde_json::json!({ "supervision": { "launch": "yes" } })
        ));
        assert!(!launch_key_set(&serde_json::json!({})));
    }

    /// The options the request carries pass; any other option is named, not
    /// dropped, including one that narrows the agent's authority.
    #[test]
    fn test_session_supervision_an_option_a_supervised_launch_cannot_carry_is_refused() {
        #[derive(clap::Parser)]
        struct Launch {
            #[command(flatten)]
            common: crate::common_agent_flags::CommonAgentFlags,
        }
        let parse = |args: &[&str]| {
            let mut argv = vec!["ah"];
            argv.extend_from_slice(args);
            <Launch as clap::Parser>::try_parse_from(argv).expect("launcher flags").common
        };
        let carried = parse(&[
            "--model",
            "sonnet",
            "--supervised",
            "--no-sandbox",
            "--working-copy",
            "worktree",
        ]);
        assert_eq!(uncarried_option(&carried).unwrap(), None);
        // As `AgentLaunch::run` leaves it: the flags' resolved spec is set
        // before the supervised launch is asked for, and is not an option.
        let mut resolved = carried.clone();
        resolved.resolved_sandbox = Some(
            crate::sandbox_selection::resolve_invocation(
                crate::sandbox_selection::SandboxInvocation {
                    selection: &resolved.sandbox_selection,
                    overrides: &resolved.sandbox_overrides,
                    extra: &[],
                    extra_overrides: &[],
                    default_profile: crate::sandbox_selection::DEFAULT_PROFILE,
                },
                &ah_config_types::sandbox_profiles::EffectiveConfig::default(),
                &|_| None,
            )
            .expect("--no-sandbox resolves"),
        );
        assert_eq!(uncarried_option(&resolved).unwrap(), None);
        // And the carried `--no-sandbox` reaches the daemon's task as
        // `sandbox.profile = "disabled"`: no `sandbox` would now run the agent
        // under `local` (Sandbox Profiles SBP-M3, decision B).
        let carried_sandbox = sandbox::task_sandbox(
            resolved.resolved_sandbox.as_ref().expect("resolved above"),
            &|_| None,
        )
        .expect("disabled is carried");
        assert_eq!(
            carried_sandbox.and_then(|sandbox| sandbox.profile).as_deref(),
            Some("disabled")
        );
        let profile = parse(&["--sandbox-profile", "devcontainer"]);
        let option = uncarried_option(&profile).unwrap().expect("refused");
        assert!(option.contains("sandbox_profile"), "{option}");
        let narrowed = parse(&["--read-only-workspace"]);
        let option = uncarried_option(&narrowed).unwrap().expect("refused");
        assert!(option.contains("read_only_workspace"), "{option}");
        let network = parse(&["--allow-network", "true"]);
        let option = uncarried_option(&network).unwrap().expect("refused");
        assert!(option.contains("allow_network"), "{option}");
    }

    #[test]
    fn only_a_named_working_copy_is_carried() {
        use ah_fs_snapshots::WorkingCopyMode as Mode;
        assert_eq!(rest_working_copy(Mode::InPlace).unwrap(), "in_place");
        assert_eq!(rest_working_copy(Mode::Worktree).unwrap(), "git_worktree");
        assert!(rest_working_copy(Mode::Isolated).is_err());
    }
}
