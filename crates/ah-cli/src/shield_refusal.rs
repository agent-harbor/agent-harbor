// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launches that end before anything starts, because the secret shielding
//! somebody asked for would not be what the agent gets
//! (`specs/Outbound-Secret-Shielding.md` § "Launches that are refused"):
//!
//! - `strict`, whoever asks for it and whatever else asks for less;
//! - shielding that is on, for a launch whose agent no masking proxy wraps;
//! - a `--secret-shield` or `--shield-*` flag, or a mode in
//!   `AH_SECRET_SHIELD_MODE`, on a launch that does not carry it to the proxy.
//!
//! `off` asks for nothing and is never refused. Every refusal names the place
//! and no value. The department patterns of connectors are not looked at here
//! (`crate::agent::extensions_launch`).

use std::path::Path;
use std::sync::OnceLock;

use ah_config_types::secret_shielding::{SecretShieldMode, SecretShieldingConfig, SecretSource};
use anyhow::bail;
use config_core::Scope;
use config_core::shield_refusal::{
    MODE_KEY, MODE_VARIABLE, STRICT_IS_UNAVAILABLE, mode_of_variable, place_of,
};

use crate::agent_launchers::{
    SHIELD_VALUE_VARS, secret_shielding_env_exports_for_launch, shield_values,
    withhold_shield_value, withhold_shield_values_from_the_environment,
};
use crate::common_agent_flags::CommonAgentFlags;
use crate::config::ConfigResult;

/// The variable of the pattern backstop.
const PATTERNS_VARIABLE: &str = "AH_SHIELD_PATTERNS";

/// Why the `--config` file of this process's command line lets no agent start.
static CONFIG_FLAG_REFUSAL: OnceLock<String> = OnceLock::new();

/// Look at what the `--config` file asks of the shield. Only `main` reads that
/// file: a launch resolves its settings without it, so shielding it asks for
/// would be lost.
pub fn note_the_config_flag(config: &ConfigResult) {
    let provenance = &config.provenance;
    // Also below a pin, which hides the file's value from the merge.
    let asks = provenance.changes.iter().chain(&provenance.dropped).any(|(key, values)| {
        key.starts_with("secret-shielding.")
            && values.iter().any(|(scope, value)| {
                *scope == Scope::CliConfig
                    && !(value == "off"
                        || value == false
                        || value.as_array().is_some_and(Vec::is_empty))
            })
    });
    let unusable: Vec<_> = config
        .layer_errors
        .iter()
        .filter(|error| error.scope == Scope::CliConfig)
        .cloned()
        .collect();
    let refusal = if asks {
        Some(
            "refusing to launch: the file given with `--config` asks for secret shielding, and a \
             launch does not take its shield from that file; nothing was started. Write \
             `mode = \"off\"` under `[secret-shielding]` there, or put the section in the user's \
             or the repository's configuration file"
                .to_string(),
        )
    } else {
        let place = |scope| place_of(scope).to_string();
        config_core::shield_refusal::refusal(&Default::default(), &unusable, &place)
            .map(|(_, why)| why)
    };
    if let Some(refusal) = refusal {
        // Once per process: `main` loads its configuration once.
        let _ = CONFIG_FLAG_REFUSAL.set(refusal);
    }
}

/// The configuration of a launch in `cwd`, from the repository around it, and
/// refused when it asks for `strict` or names the shield and cannot be read.
/// `None` when it cannot be read and nothing readable names the shield: nobody
/// asked, and such a launch ends or goes on for its other reasons.
fn checked_configuration(cwd: Option<&Path>) -> anyhow::Result<Option<ConfigResult>> {
    let root = crate::agent::start::AgentStartArgs::policy_floor_repo_root(cwd);
    let text = root.as_deref().map(Path::to_string_lossy);
    let config = match crate::config::load_config(text.as_deref(), None, None) {
        Ok(config) => config,
        // What a server handed over holds the organization's settings, which
        // are not known here when it cannot be read.
        Err(_)
            if crate::config::launch_task_configuration().is_none()
                && !a_file_names_the_shield(root.as_deref()) =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(error.context(
                "refusing to launch: the configuration cannot be read, so what it asks of secret \
                 shielding is not known; nothing was started",
            ));
        }
    };
    let place = |scope| place_with_its_file(&config, scope);
    let refused =
        config_core::shield_refusal::refusal(&config.provenance, &config.layer_errors, &place);
    if let Some((_, why)) = refused {
        bail!(why);
    }
    Ok(Some(config))
}

/// Whether a readable configuration file of a launch in `root` names the shield.
fn a_file_names_the_shield(root: Option<&Path>) -> bool {
    let paths = config_core::paths::discover_paths(root);
    let managed = config_core::paths::managed_config_path(&paths.system);
    [
        Some(paths.system),
        managed,
        Some(paths.user),
        paths.repo,
        paths.repo_user,
    ]
    .into_iter()
    .flatten()
    .any(|file| std::fs::read_to_string(file).is_ok_and(|text| text.contains("shielding")))
}

/// `scope` in words, with the path of its file when it is one of this computer.
fn place_with_its_file(config: &ConfigResult, scope: Scope) -> String {
    let file = match scope {
        Scope::System => Some(config.paths.system.clone()),
        Scope::Managed => config_core::paths::managed_config_path(&config.paths.system),
        Scope::User => Some(config.paths.user.clone()),
        Scope::Repo => config.paths.repo.clone(),
        Scope::RepoUser => config.paths.repo_user.clone(),
        _ => None,
    };
    let place = place_of(scope);
    file.map_or_else(
        || place.to_string(),
        |file| format!("{place} ({})", file.display()),
    )
}

/// The mode the variable asks for.
///
/// # Errors
///
/// `strict`, or a word that is no mode.
fn mode_in_the_environment() -> anyhow::Result<SecretShieldMode> {
    match mode_of_variable(std::env::var_os(MODE_VARIABLE).as_deref()) {
        Ok(SecretShieldMode::Strict) => {
            bail!(
                "refusing to launch: {MODE_VARIABLE} is set; {STRICT_IS_UNAVAILABLE}. To go on, \
                 {UNSET_THE_VARIABLE}"
            )
        }
        Ok(mode) => Ok(mode),
        Err(unknown) => bail!(
            "refusing to launch: {unknown}; nothing was started. To go on, {UNSET_THE_VARIABLE}"
        ),
    }
}

/// Refuse a launch in `cwd` for which anybody asks for `strict`: the flag, the
/// variable, the `--config` file, or any layer of the configuration, whichever
/// of them wins. Reads only.
///
/// # Errors
///
/// The refusal; also a mode, a layer or a configuration that cannot be read.
pub(crate) fn refuse_strict(
    flag: Option<SecretShieldMode>,
    cwd: Option<&Path>,
) -> anyhow::Result<()> {
    refuse_strict_and_answer(flag, cwd).map(drop)
}

fn refuse_strict_and_answer(
    flag: Option<SecretShieldMode>,
    cwd: Option<&Path>,
) -> anyhow::Result<(Option<ConfigResult>, SecretShieldMode)> {
    if flag == Some(SecretShieldMode::Strict) {
        bail!(
            "refusing to launch: `--secret-shield` is given; {STRICT_IS_UNAVAILABLE}. Give `on` \
             or `off` there, or leave the flag out"
        );
    }
    let variable = mode_in_the_environment()?;
    if let Some(refusal) = CONFIG_FLAG_REFUSAL.get() {
        bail!(refusal.clone());
    }
    Ok((checked_configuration(cwd)?, variable))
}

/// Refuse a launch in `cwd` whose agent no masking proxy wraps, when shielding
/// is on for it. `why` completes "but …". `off` is `None` for a launch that has no
/// `--secret-shield`, else whether it says `off`, which a launch honors over its
/// configuration, not over the variable.
///
/// Every place that starts an agent without the capture wrapper asks this
/// before it writes or sends anything. [`refuse_strict`] is part of it.
///
/// # Errors
///
/// The refusal, or one of [`refuse_strict`]. It says how to go on without the
/// shield: with the flag, by unsetting the variable, or in which file.
pub(crate) fn refuse_unmasked(
    cwd: Option<&Path>,
    off: Option<bool>,
    why: &str,
) -> anyhow::Result<()> {
    let (config, variable) = refuse_strict_and_answer(None, cwd)?;
    let by_the_variable = variable != SecretShieldMode::Off;
    let configured = config.filter(|config| {
        let shielding = config.config.secret_shielding();
        off != Some(true)
            && shielding.is_some_and(|it| it.effective_mode() != SecretShieldMode::Off)
    });
    let Some(config) = configured else {
        if !by_the_variable {
            return Ok(());
        }
        bail!(
            "refusing to launch: secret shielding is on ({MODE_VARIABLE}), but {why}, so nothing \
             would be masked; nothing was started. To go on without it, {UNSET_THE_VARIABLE}"
        );
    };
    let place = config.provenance.winner.get(MODE_KEY).map_or_else(
        || "the configuration".to_string(),
        |scope| place_with_its_file(&config, *scope),
    );
    // A recorder and the launch itself hand the configured mode on in the
    // variable, so one that is set need not be the user's own.
    let also = if by_the_variable {
        "; if you set AH_SECRET_SHIELD_MODE yourself, unset it too"
    } else {
        ""
    };
    let for_this_launch = if off.is_some() && !by_the_variable {
        "for this launch only: add `--secret-shield off`; for every launch: "
    } else {
        ""
    };
    bail!(
        "refusing to launch: secret shielding is on (`{MODE_KEY}`), but {why}, so nothing would \
         be masked; nothing was started. To go on without it, {for_this_launch}write `mode = \
         \"off\"` under `[secret-shielding]` in {place}{also}"
    )
}

/// How a launch goes on without what the variable asks for.
const UNSET_THE_VARIABLE: &str = "unset AH_SECRET_SHIELD_MODE for this launch";

/// [`refuse_unmasked`] with [`refuse_strict`]'s other places, for an agent `ah`
/// starts outside `ah agent start`, by its own program: nothing masks there.
///
/// # Errors
///
/// As [`refuse_unmasked`].
pub fn refuse_an_agent_without_the_proxy(cwd: Option<&Path>, what: &str) -> anyhow::Result<()> {
    refuse_unmasked(
        cwd,
        None,
        &format!("{what} runs the agent without the proxy that masks"),
    )
}

/// The flags of the shield that ask for protection, by name.
fn flags_that_ask(common: &CommonAgentFlags) -> Vec<&'static str> {
    [
        (
            "--secret-shield",
            common.secret_shield.is_some_and(|mode| mode != SecretShieldMode::Off),
        ),
        ("--shield-secret", !common.shield_secret.is_empty()),
        ("--shield-from", !common.shield_from.is_empty()),
        ("--shield-patterns", common.shield_patterns == Some(true)),
    ]
    .into_iter()
    .filter_map(|(flag, given)| given.then_some(flag))
    .collect()
}

/// Refuse the flags of the shield on a launch that does not carry them to the
/// proxy: `carried` is what reaches it, in the variables the wrapper reads.
///
/// # Errors
///
/// The refusal, which names the flags and no value; a `--shield-secret` file
/// that cannot be read.
fn refuse_lost_flags(
    common: &CommonAgentFlags,
    carried: &[(String, String)],
) -> anyhow::Result<()> {
    let asked = flags_that_ask(common);
    if asked.is_empty() {
        return Ok(());
    }
    let on = |variable: &str| {
        carried
            .iter()
            .any(|(name, value)| name == variable && value.trim().eq_ignore_ascii_case("on"))
    };
    let holds = |variable: &str, wanted: &[String]| {
        wanted.iter().all(|entry| {
            carried
                .iter()
                .filter(|(name, _)| name == variable)
                .any(|(_, list)| list.split('\u{1f}').any(|held| held == entry))
        })
    };
    let given = common.secret_shielding_override()?.unwrap_or_default();
    let list = |of: fn(&SecretSource) -> &Vec<String>| -> Vec<String> {
        given.secrets.iter().flat_map(|source| of(source).iter().cloned()).collect()
    };
    let shielded = on(MODE_VARIABLE);
    let lost: Vec<&str> = asked
        .into_iter()
        .filter(|flag| {
            let arrives = match *flag {
                "--shield-secret" => holds(SHIELD_VALUE_VARS[0], &list(|source| &source.values)),
                "--shield-from" => holds(SHIELD_VALUE_VARS[1], &list(|source| &source.from_files)),
                "--shield-patterns" => on(PATTERNS_VARIABLE),
                _ => true,
            };
            !(shielded && arrives)
        })
        .collect();
    if lost.is_empty() {
        return Ok(());
    }
    bail!(
        "refusing to launch: {} would have no effect on this launch, so what it names would not \
         be masked; nothing was started. Leave that out for this launch, or launch with recording \
         and with secret shielding on, or set `[secret-shielding]` in the configuration",
        lost.join(", ")
    )
}

/// What reaches the proxy of a launch this process makes without a recorder:
/// its own variables and the configuration.
fn carried_without_a_recorder(cwd: Option<&Path>) -> anyhow::Result<Vec<(String, String)>> {
    let cwd = cwd.map(Path::to_string_lossy);
    let mut carried = secret_shielding_env_exports_for_launch(None, cwd.as_deref())?;
    for name in [MODE_VARIABLE, PATTERNS_VARIABLE] {
        if let Ok(value) = std::env::var(name) {
            carried.push((name.to_string(), value));
        }
    }
    for name in SHIELD_VALUE_VARS {
        if let Some(value) = shield_values(name) {
            carried.push((name.to_string(), value));
        }
    }
    Ok(carried)
}

/// Hand one shield variable to the proxy of this process's launch, and lose
/// nothing it already holds: a list grows, and the pattern backstop stays on.
pub(crate) fn carry_to_the_proxy(name: &str, value: &str) {
    if SHIELD_VALUE_VARS.contains(&name) {
        let held = shield_values(name).unwrap_or_default();
        let mut entries: Vec<&str> = held.split('\u{1f}').filter(|e| !e.is_empty()).collect();
        for entry in value.split('\u{1f}') {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
        let list = entries.join("\u{1f}");
        // What was handed over outside the environment stays outside.
        if held.is_empty() || std::env::var_os(name).is_some() {
            std::env::set_var(name, list);
        } else {
            withhold_shield_value(name, list);
        }
    } else if name != PATTERNS_VARIABLE || !patterns_are_on() {
        std::env::set_var(name, value);
    }
}

/// Whether the variable already switches the pattern backstop on, in the words
/// `secret_shielding_launch_args` reads.
fn patterns_are_on() -> bool {
    std::env::var(PATTERNS_VARIABLE).is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "on" | "1" | "true"
        )
    })
}

const ON_A_SERVER: &str = "the session runs on a server, which is not sent this setting";

/// The refusals of a session created on the server at `url`, before it is sent.
///
/// A server at a loopback address runs on this computer: the launch it makes
/// reads the configuration files here itself, and only the variable is lost. Any
/// other server knows nothing of the shield asked for here. `url` may also be the
/// name of a server, which counts as another computer, and `placed` says that the
/// launch names the computers that may run it. `off` as in [`refuse_unmasked`].
///
/// # Errors
///
/// The refusal.
pub(crate) fn check_a_launch_on_a_server(
    url: &str,
    placed: bool,
    cwd: Option<&Path>,
    off: Option<bool>,
) -> anyhow::Result<()> {
    let here = !placed
        && url
            .parse::<reqwest::Url>()
            .is_ok_and(|url| crate::llm_proxy_client::url_host_is_loopback(&url));
    if !here {
        return refuse_unmasked(cwd, off, ON_A_SERVER);
    }
    refuse_strict(None, cwd)?;
    if mode_in_the_environment()? == SecretShieldMode::Off {
        return Ok(());
    }
    bail!(
        "refusing to launch: {MODE_VARIABLE} asks for secret shielding, and the server that runs \
         the session does not get it; nothing was started. To go on, {UNSET_THE_VARIABLE}, and set \
         `[secret-shielding]` in the configuration to keep the shield"
    )
}

/// The refusals of a launch that becomes `ah agent start` in this process
/// (`--no-record`, `ah code`, `ah acp client`, `--server`).
///
/// # Errors
///
/// The refusal.
pub(crate) fn check_unrecorded_launch(common: &CommonAgentFlags) -> anyhow::Result<()> {
    let cwd = common.cwd.as_deref();
    refuse_strict(common.secret_shield, cwd)?;
    if common.server_target().is_some() {
        return refuse_lost_flags(common, &[]);
    }
    if flags_that_ask(common).is_empty() {
        return Ok(());
    }
    refuse_lost_flags(common, &carried_without_a_recorder(cwd)?)
}

/// The refusals of `ah <agent>` and `ah session new`, before anything is
/// written, recorded, detached or sent.
///
/// # Errors
///
/// The refusal.
pub(crate) fn check_direct_launch(common: &CommonAgentFlags) -> anyhow::Result<()> {
    let cwd = common.cwd.as_deref();
    let off = Some(common.secret_shield == Some(SecretShieldMode::Off));
    check_the_flags_of_a_direct_launch(common)?;
    if let Some(server) = common.server_target() {
        let placed = common.executor.is_some() || !common.requires.is_empty();
        return check_a_launch_on_a_server(&server, placed, cwd, off);
    }
    if common.no_monitoring {
        return refuse_unmasked(cwd, off, NO_MONITORING);
    }
    Ok(())
}

const NO_MONITORING: &str = "`--no-monitoring` leaves out the proxy that masks";

fn check_the_flags_of_a_direct_launch(common: &CommonAgentFlags) -> anyhow::Result<()> {
    if common.no_record || common.server_target().is_some() || common.no_monitoring {
        check_unrecorded_launch(common)?;
        if common.no_monitoring {
            return refuse_lost_flags(common, &[]);
        }
        return Ok(());
    }
    refuse_strict(common.secret_shield, common.cwd.as_deref())?;
    if flags_that_ask(common).is_empty() {
        return Ok(());
    }
    // What the recorder hands to the launch it records.
    let cwd = common.cwd.as_deref().map(Path::to_string_lossy);
    let exports = secret_shielding_env_exports_for_launch(
        common.secret_shielding_override()?,
        cwd.as_deref(),
    )?;
    refuse_lost_flags(common, &exports)
}

/// Refuse a supervised launch whose shield is set in the variable only: the
/// daemon makes the launch, with the configuration and without this process's
/// environment.
///
/// # Errors
///
/// The refusal.
pub(crate) fn refuse_the_variable_for_the_daemon() -> anyhow::Result<()> {
    if mode_in_the_environment()? == SecretShieldMode::Off {
        return Ok(());
    }
    bail!(
        "refusing to launch: {MODE_VARIABLE} asks for secret shielding, and a supervised launch \
         does not carry it to the daemon; nothing was started. To go on, {UNSET_THE_VARIABLE}, and \
         set `[secret-shielding]` in the configuration to keep the shield, or launch without \
         --supervised"
    )
}

impl crate::agent::start::AgentStartArgs {
    /// The refusals of every `ah agent start`, before it writes, sends or
    /// starts anything. `server`: where the session is created, if not here.
    ///
    /// # Errors
    ///
    /// The refusal.
    pub(crate) fn refuse_a_lost_shield(&self, server: Option<&str>) -> anyhow::Result<()> {
        if let Some(server) = server {
            let cwd = self.cwd.as_deref();
            let placed = self.executor.is_some() || !self.requires.is_empty();
            return check_a_launch_on_a_server(server, placed, cwd, self.secret_shield_off);
        }
        let why = if self.is_remote_executor_launch() {
            "the agent runs in a guest that no proxy here wraps"
        } else if self.no_monitoring {
            NO_MONITORING
        } else if !self.request_capture_should_wrap_agent(self.agent) {
            // Off, a proxy of the launch's own, which gets the login before the
            // agent starts, or inside a captured session, whose proxy knows
            // neither this agent's provider nor what this launch declares.
            "request capture, whose proxy masks, does not wrap this launch"
        } else {
            refuse_strict(None, self.cwd.as_deref())?;
            return self.keep_the_shield_of_the_launch_folder();
        };
        self.refuse_unmasked_shield(why)
    }

    /// Hand what the configuration of the launch's folder asks of the shield to
    /// the proxy, as a recorder does for the launch it records. The agent may
    /// run in a worktree, which has no file of the folder that git does not
    /// track, such as `.agents/config.user.toml`; and a mode from the variable
    /// alone also masks what the configuration declares.
    fn keep_the_shield_of_the_launch_folder(&self) -> anyhow::Result<()> {
        let on = mode_in_the_environment()? == SecretShieldMode::On;
        if self.secret_shield_off == Some(true) && !on {
            return Ok(());
        }
        let mode = on.then(|| SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            ..SecretShieldingConfig::default()
        });
        let cwd = self.cwd.as_deref().map(Path::to_string_lossy);
        for (name, value) in secret_shielding_env_exports_for_launch(mode, cwd.as_deref())? {
            carry_to_the_proxy(&name, &value);
        }
        // Nothing this launch starts on its way to the agent inherits them.
        withhold_shield_values_from_the_environment();
        Ok(())
    }

    /// [`refuse_unmasked`] for this launch.
    ///
    /// # Errors
    ///
    /// The refusal.
    pub(crate) fn refuse_unmasked_shield(&self, why: &str) -> anyhow::Result<()> {
        refuse_unmasked(self.cwd.as_deref(), self.secret_shield_off, why)
    }
}

/// Refuse `ah agent record -- <program>` for an agent's own program, which the
/// recorder starts without a proxy. `ah` itself makes the checks of the launch
/// it is asked for. Any other program is not known to be an agent.
///
/// # Errors
///
/// The refusal.
pub fn refuse_a_recorded_agent(program: &str) -> anyhow::Result<()> {
    let name = Path::new(program).file_stem().and_then(|name| name.to_str()).unwrap_or(program);
    let is_an_agent = matches!(
        name,
        "cursor-agent" | "agy" | "claude-agent-acp" | "codex-acp"
    ) || name.parse::<ah_domain_types::AgentSoftware>().is_ok();
    if !is_an_agent {
        return Ok(());
    }
    refuse_an_agent_without_the_proxy(None, "`ah agent record`")
}

#[cfg(test)]
#[path = "shield_refusal_tests.rs"]
mod tests;
