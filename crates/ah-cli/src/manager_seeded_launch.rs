// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah manager tui --workspace <dir>`: the seeded launch
//! (`specs/Manager-Agent.md` § "The seed script"; `FM-AREQ4`, `FM-AREQ36`,
//! `FM-AREQ33`; approved by the operator 2026-11-24).
//!
//! 1. The **baseline** S is started as `ah claude --non-interactive` in the
//!    current directory, with the seed script in its feed spec. The proxy
//!    plays the script, the agent runs its calls, and the run ends at the
//!    hand-off turn. S never reaches the model.
//! 2. S's synthesized-turn ledger must hold `manager_seed_handoff` for S. A
//!    `manager_seed_failed` record, or neither, ends the launch with the
//!    reason: a failed S refuses every later turn, so it is never forked.
//! 3. The **operator's fork** of S replaces this process, attached to the
//!    terminal. Its requests are forwarded upstream. When the workspace names
//!    watches, its first message asks the model to arm them.
//!
//! S and every fork share one launch configuration: this directory, the
//! inherited variables, `CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS=1` and the
//! system prompt file. Only the operator's fork keeps the `operator-env`
//! variables, which are removed from S's environment.

#![allow(clippy::disallowed_methods)] // A CLI command: it reports its progress on stderr.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_domain_types::manager_feed_launch::NO_MODEL_FALLBACK_ENV;
use ah_domain_types::manager_feed_launch::{
    ManagerFeedLaunch, ManagerFeedLaunchKind, ManagerLaunchConfig,
};
use ah_domain_types::manager_seed::{SEED_AGENT_ENV, SEED_START_PROMPT};
use anyhow::{Context, Result};

use crate::manager_seed_assembly::SeedAssembly;

/// The variable every Manager process is told its part by.
pub const FORK_ROLE_ENV: &str = ah_domain_types::manager_feed_launch::MANAGER_FORK_ROLE_ENV;

/// One `ah` invocation of the launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    /// The arguments after `ah`.
    pub args: Vec<String>,
    /// Variables set on top of the launching environment.
    pub env_set: BTreeMap<String, String>,
    /// Variables removed from the launching environment.
    pub env_remove: Vec<String>,
}

/// The whole launch, planned before anything runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeededLaunch {
    /// S's conversation id.
    pub conversation: String,
    /// The operator's fork's conversation id.
    pub fork_conversation: String,
    /// Everything of this baseline: feed state, prompt file, captures.
    pub state_dir: PathBuf,
    /// The system prompt file S and every fork are started with.
    pub system_prompt_file: PathBuf,
    /// Where S's ledger is written.
    pub baseline_ledger: PathBuf,
    /// S's feed-stage state directory.
    pub feed_state: PathBuf,
    /// The launch configuration S and every fork share.
    pub launch_config: ManagerLaunchConfig,
    /// S's launch.
    pub baseline: LaunchCommand,
    /// The operator's fork's launch.
    pub fork: LaunchCommand,
}

/// The first message of the operator's fork when the workspace names watches:
/// it asks the model to arm each one with its stream-watching tool, and to
/// re-arm it at its expiry notice (Claude Code ends a `Monitor` stream after
/// 30 minutes). `None` without watches: the fork then waits for the operator.
pub fn watches_message(seed: &SeedAssembly) -> Option<String> {
    if seed.watches.is_empty() {
        return None;
    }
    let mut text = String::from(
        "Agent Harbor's launcher: you are now the operator's conversation. Arm your \
         watches: start each command below with your Monitor tool, and re-arm it \
         whenever its expiry notice arrives. Then wait for the operator.\n",
    );
    for watch in &seed.watches {
        text.push_str(&format!("- {}: `{}`", watch.name, watch.command));
        if let Some(description) = &watch.description {
            text.push_str(&format!(" ({description})"));
        }
        text.push('\n');
    }
    Some(text)
}

/// Plans the launch of `seed` in `cwd`, keeping its state under
/// `state_root/manager-seed/<S>`. `resume` renders Claude Code's resume of a
/// conversation (the recovery capability registry's recipe).
///
/// # Errors
///
/// A spec that does not validate, or a resume that cannot be rendered.
pub fn plan(
    seed: &SeedAssembly,
    cwd: &Path,
    state_root: &Path,
    conversation: &str,
    fork_conversation: &str,
    resume: &dyn Fn(&str) -> Result<Vec<String>>,
) -> Result<SeededLaunch> {
    let state_dir = state_root.join("manager-seed").join(conversation);
    let feed_state = state_dir.join("feed");
    let system_prompt_file = state_dir.join("system-prompt.md");
    let baseline_capture = state_dir.join("capture").join("baseline");
    let fork_capture = state_dir.join("capture").join("operator");

    let mut env: BTreeMap<String, String> = seed.env.clone();
    for (name, value) in SEED_AGENT_ENV {
        env.insert((*name).to_string(), (*value).to_string());
    }
    // `manager.model-fallback = false`: S and every fork fail a turn whose
    // model is refused rather than continue on another (Manager-Agent.md §
    // The seed script, "When the model is refused"). In the environment they
    // share, so the launch configuration carries it to the event forks.
    if !seed.model_fallback {
        env.insert(NO_MODEL_FALLBACK_ENV.to_string(), "1".to_string());
    }
    let launch_config = ManagerLaunchConfig {
        workdir: Some(cwd.to_path_buf()),
        env: env.clone(),
        append_system_prompt_file: Some(system_prompt_file.clone()),
        pinned_executor: None,
        sandbox: seed.sandbox,
        account: seed.account.clone(),
        model: seed.model.clone(),
    };
    let shared_config = launch_config.clone();
    let common = |args: &mut Vec<String>| {
        args.extend(
            [
                "claude",
                "--working-copy",
                "in-place",
                // The conversation must be where every fork looks for it.
                "--home-isolation",
                "host",
                "--cwd",
            ]
            .map(String::from),
        );
        args.push(cwd.to_string_lossy().into_owned());
        // The posture of the baseline and every fork (operator ruling
        // 2026-12-04): stated, never left to the launching user's defaults,
        // since remote mode refuses the sandbox without the network.
        args.extend(seed.sandbox.launcher_args());
        // One account for S and every fork: Claude Code's native fork works
        // only on one account (Manager-Agent.md).
        if let Some(account) = &seed.account {
            args.extend(["--account".to_string(), account.clone()]);
        }
        // One model for S and every fork: the workspace's `manager.model`
        // (Manager-Agent.md § The seed script, "One model").
        if let Some(model) = &seed.model {
            args.extend(["--model".to_string(), model.clone()]);
        }
    };

    let baseline_launch = ManagerFeedLaunch {
        conversation: conversation.to_string(),
        launch: ManagerFeedLaunchKind::Start,
        state_dir: feed_state.clone(),
        fork_conversation: None,
        launch_config: Some(launch_config.clone()),
    };
    let mut baseline_spec = baseline_launch.to_feed_spec()?;
    baseline_spec.seed = Some(seed.script.clone());
    let mut args = Vec::new();
    common(&mut args);
    args.push("--non-interactive".into());
    args.push("--allowed-tools".into());
    args.push(serde_json::to_string(&seed.allowed_tools)?);
    args.push("--manager-feed".into());
    args.push(serde_json::to_string(&baseline_spec)?);
    args.push(SEED_START_PROMPT.into());
    args.extend(baseline_launch.cli_args(resume)?);
    let mut baseline_env = env.clone();
    baseline_env.insert(FORK_ROLE_ENV.into(), "baseline".into());
    baseline_env.insert(
        "AH_REQUEST_CAPTURE_OUT_DIR".into(),
        baseline_capture.to_string_lossy().into_owned(),
    );
    let baseline = LaunchCommand {
        args,
        env_set: baseline_env,
        env_remove: seed.operator_env.keys().cloned().collect(),
    };

    let fork_launch = ManagerFeedLaunch {
        conversation: conversation.to_string(),
        launch: ManagerFeedLaunchKind::Fork,
        state_dir: feed_state.clone(),
        fork_conversation: Some(fork_conversation.to_string()),
        launch_config: Some(launch_config),
    };
    let fork_spec = fork_launch.to_feed_spec()?;
    let mut args = Vec::new();
    common(&mut args);
    args.push("--manager-feed".into());
    args.push(serde_json::to_string(&fork_spec)?);
    if let Some(message) = watches_message(seed) {
        args.push(message);
    }
    args.extend(fork_launch.cli_args(resume)?);
    let mut fork_env = env;
    fork_env.extend(seed.operator_env.clone());
    fork_env.insert(FORK_ROLE_ENV.into(), "operator".into());
    fork_env.insert(
        "AH_REQUEST_CAPTURE_OUT_DIR".into(),
        fork_capture.to_string_lossy().into_owned(),
    );
    let fork = LaunchCommand {
        args,
        env_set: fork_env,
        env_remove: Vec::new(),
    };

    Ok(SeededLaunch {
        conversation: conversation.to_string(),
        fork_conversation: fork_conversation.to_string(),
        baseline_ledger: baseline_capture
            .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE),
        state_dir,
        system_prompt_file,
        feed_state,
        launch_config: shared_config,
        baseline,
        fork,
    })
}

/// How S's seeded start ended, by its ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedOutcome {
    /// `manager_seed_handoff`: S may be forked.
    HandedOff,
    /// `manager_seed_failed`: why, as the proxy recorded it.
    Failed(String),
    /// Neither record for S.
    Unfinished,
}

/// S's outcome from the ledger `text` (one JSON record a line), for the
/// conversation `conversation`.
pub fn seed_outcome(text: &str, conversation: &str) -> SeedOutcome {
    let mut outcome = SeedOutcome::Unfinished;
    for record in text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["conversation"] == conversation)
    {
        match record["kind"].as_str() {
            Some("manager_seed_handoff") => return SeedOutcome::HandedOff,
            Some("manager_seed_failed") => {
                let field = |key: &str| match &record[key] {
                    serde_json::Value::Null => "?".to_string(),
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                outcome = SeedOutcome::Failed(format!(
                    "step {} call {} ({}): {}: {}",
                    field("step"),
                    field("call"),
                    field("tool"),
                    field("reason"),
                    field("error")
                ));
            }
            _ => {}
        }
    }
    outcome
}

/// `ah` runs `launch`, and `AH_BIN` names that same `ah`: a recorded launch
/// re-runs itself as `$AH_BIN`, so an `AH_BIN` inherited from the launching
/// shell (a Home Manager generation naming an older package) would make S's
/// inner launch an older build, one whose feed spec drops the seed script.
fn command(ah: &Path, launch: &LaunchCommand) -> std::process::Command {
    let mut command = std::process::Command::new(ah);
    command.args(&launch.args);
    for name in &launch.env_remove {
        command.env_remove(name);
    }
    command.envs(&launch.env_set);
    command.env("AH_BIN", ah);
    command
}

/// This build's `ah`: the package's `ah` wrapper beside the running
/// executable when there is one (the Nix packages run `.ah-wrapped` through
/// it, and `AH_BIN` names the wrapper: `nix/lib/agent-harbor-wrapper.nix`),
/// else the running executable.
fn this_build_ah(running: &Path) -> std::path::PathBuf {
    let wrapper = running.with_file_name(if cfg!(windows) { "ah.exe" } else { "ah" });
    if wrapper.is_file() {
        wrapper
    } else {
        running.to_path_buf()
    }
}

/// The workspace's `manager.model`, as the standard precedence chain
/// resolves it from `workspace` (`AH_MANAGER_MODEL`, then the repo-user,
/// repo, workspace, user and system `[manager] model`): the model S and every
/// fork of it run (Manager-Agent.md § The seed script, "One model"). `None`
/// when no layer sets it, and each process runs the agent's default.
///
/// # Errors
///
/// The configuration cannot be loaded, or a layer holds a value that is not a
/// model name.
pub fn workspace_manager_model(workspace: &Path) -> Result<Option<String>> {
    let config = crate::config::load_config(Some(&workspace.to_string_lossy()), None, None)
        .context("loading the workspace's configuration for manager.model")?;
    let (_, model) =
        crate::manager_session_agent::layered_manager_agent(None, None, &config.provenance)?;
    Ok(model)
}

/// The workspace's `manager.model-fallback`, as the standard precedence
/// chain resolves it from `workspace` (`true` when no layer sets it): whether
/// Claude Code may run S and its forks on another model when theirs is
/// refused.
///
/// # Errors
///
/// The configuration cannot be loaded, or a layer holds a value that is not a
/// boolean.
pub fn workspace_model_fallback(workspace: &Path) -> Result<bool> {
    let config = crate::config::load_config(Some(&workspace.to_string_lossy()), None, None)
        .context("loading the workspace's configuration for manager.model-fallback")?;
    crate::manager_session_agent::layered_model_fallback(&config.provenance)
}

/// What `ah manager tui --print-seed` prints: the script, system prompt,
/// allowed tools, watches, the names of the inherited variables (their
/// values may be private), the sandbox, the model and whether Claude Code may
/// substitute another.
pub fn printed_seed(seed: &SeedAssembly) -> serde_json::Value {
    serde_json::json!({
        "script": seed.script,
        "systemPrompt": seed.system_prompt,
        "allowedTools": seed.allowed_tools,
        "watches": seed.watches,
        "inheritedEnv": seed.env.keys().collect::<Vec<_>>(),
        "operatorEnv": seed.operator_env.keys().collect::<Vec<_>>(),
        "sandbox": seed.sandbox.as_str(),
        "model": seed.model,
        "modelFallback": seed.model_fallback,
    })
}

/// The body that registers S with the local server, so its Manager forks S
/// at events (`POST /api/v1/manager/baseline`).
pub fn registration(launch: &SeededLaunch, workspace: &Path) -> serde_json::Value {
    serde_json::json!({
        "conversation": launch.conversation,
        "stateDir": launch.feed_state,
        "workspaceRoot": workspace,
        "launchConfig": launch.launch_config.to_value(),
    })
}

/// Registers S with the running local daemon (`POST
/// /api/v1/manager/baseline`), whose Manager then forks it at events. The
/// route admits only a human UI credential, so the call carries a GUI token
/// bound to this command's control-socket connection, which the daemon mints
/// only for a peer that attests unsandboxed and revokes when the connection
/// closes. Returns the daemon's answer.
///
/// # Errors
///
/// No daemon runs, no credential could be had, or the daemon refused.
pub async fn register_with_local_daemon(body: &serde_json::Value) -> Result<serde_json::Value> {
    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    let pid = match crate::daemon::read_pid_file_opt(&pid_file_path) {
        Ok(Some(pid)) if crate::daemon::is_pid_alive(pid.pid) => pid,
        _ => anyhow::bail!("no Agent Harbor daemon is running"),
    };
    let rest = pid
        .rest
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("the running daemon serves no REST endpoint"))?;
    let base = crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_file_path, rest)?;
    let mut control: ah_ipc::BoxedIpcStream = Box::new(
        ah_ipc::connect(&pid.control_sock)
            .await
            .context("connecting to the daemon's control socket")?,
    );
    let token = zeroize::Zeroizing::new(
        ah_server::rpc::client::request_ui_credential_on_stream(
            &mut control,
            ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
        )
        .await
        .map_err(|error| anyhow::anyhow!("obtaining a UI credential from the daemon: {error}"))?,
    );
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("building the HTTP client")?;
    let response = http
        .post(format!(
            "{}/api/v1/manager/baseline",
            base.trim_end_matches('/')
        ))
        .header("Authorization", format!("AhUiToken {}", token.as_str()))
        .json(body)
        .send()
        .await
        .context("calling the daemon")?;
    let status = response.status();
    let reply: serde_json::Value = response.json().await.unwrap_or(serde_json::Value::Null);
    // The token is revoked with the connection, once the call is answered.
    drop(control);
    if !status.is_success() {
        anyhow::bail!("the daemon answered {status}: {reply}");
    }
    Ok(reply)
}

/// Writes the system prompt file, starts S and waits for it, and checks its
/// ledger: `Ok` only once S has handed off.
///
/// # Errors
///
/// S could not start, or failed its seed.
pub fn seed_baseline(seed: &SeedAssembly, launch: &SeededLaunch) -> Result<()> {
    let ah = this_build_ah(&std::env::current_exe().context("the path of this ah")?);
    std::fs::create_dir_all(&launch.state_dir)
        .with_context(|| format!("creating {}", launch.state_dir.display()))?;
    std::fs::write(&launch.system_prompt_file, &seed.system_prompt)
        .with_context(|| format!("writing {}", launch.system_prompt_file.display()))?;

    eprintln!(
        "ah manager tui: seeding the Manager (conversation {}; state in {})",
        launch.conversation,
        launch.state_dir.display()
    );
    let status = command(&ah, &launch.baseline)
        .stdin(std::process::Stdio::null())
        .status()
        .context("starting the Manager's baseline")?;
    let ledger = std::fs::read_to_string(&launch.baseline_ledger).unwrap_or_default();
    match seed_outcome(&ledger, &launch.conversation) {
        SeedOutcome::HandedOff => {}
        SeedOutcome::Failed(why) => anyhow::bail!("the seed failed at {why}"),
        SeedOutcome::Unfinished => anyhow::bail!(
            "the baseline exited ({status}) without handing off; its ledger is {}",
            launch.baseline_ledger.display()
        ),
    }
    Ok(())
}

/// Replaces this process with the operator's fork of S, attached to the
/// terminal. Returns only on an error.
///
/// # Errors
///
/// The fork could not start.
pub fn exec_operator_fork(launch: &SeededLaunch) -> Result<()> {
    let ah = this_build_ah(&std::env::current_exe().context("the path of this ah")?);
    eprintln!(
        "ah manager tui: seeded; opening the operator's conversation {}",
        launch.fork_conversation
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let error = command(&ah, &launch.fork).exec();
        Err(error).context("starting the operator's conversation")
    }
    #[cfg(not(unix))]
    {
        let status = command(&ah, &launch.fork)
            .status()
            .context("starting the operator's conversation")?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

#[cfg(test)]
#[path = "manager_seeded_launch_tests.rs"]
mod tests;
