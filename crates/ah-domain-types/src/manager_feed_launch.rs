// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's proxy-fed baseline launches: what an `agents[]` entry's
//! `managerFeed` setting says about the Claude Code conversation a launch
//! belongs to (`specs/Manager-Agent.md` § "the proxy-fed baseline host",
//! `FM-AREQ36`).
//!
//! The Manager host starts every process of one baseline conversation `S`
//! through an ordinary task launch, and names in this setting which of three
//! it is:
//!
//! | `launch`  | What the process is                  | Claude Code arguments          |
//! | --------- | ------------------------------------ | ------------------------------ |
//! | `start`   | the baseline, started as `S`         | `--session-id S`               |
//! | `resume`  | a feed turn, resuming `S` in place   | `--resume S`                   |
//! | `fork`    | an event's evaluation, forking `S`   | `--resume S --fork-session`    |
//!
//! A `fork` may also name the fork's own conversation `F`
//! (`forkConversation`), a new UUID the host picks for each fork. Claude Code
//! is then started with `--session-id F` as well, so the fork writes its
//! transcript as `F.jsonl` and the recorder knows that name before the fork
//! starts (`specs/AHR-Event-Fusion.md` § "Native Session Ownership
//! Invariant", rule 4, the fork exception). A fork that names none runs under
//! an id Claude Code or the launcher picks, as before.
//!
//! The `--resume S` of `resume` and `fork` is Claude Code's resume recipe in
//! the recovery capability registry, which the caller renders
//! ([`ManagerFeedLaunch::cli_args`]).
//!
//! The setting is the Manager's own: only a launch whose caller is `manager`
//! may carry it, and only for Claude Code, the one agent this mechanism is
//! decided for. Like [`crate::launch_account`], the functions here are pure so
//! the REST server's validation, its launcher and the tests read one rule.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;

use serde_json::Value;

/// The `settings` key the Manager host names a baseline launch with.
pub const SETTING_MANAGER_FEED: &str = "managerFeed";

/// The variable every process of a seeded Manager learns its part from:
/// `baseline` for S, `event` for a fork the host starts at an event,
/// `operator` for the fork the terminal is attached to
/// (`specs/Manager-Agent.md` § "The seed script").
pub const MANAGER_FORK_ROLE_ENV: &str = "AH_MANAGER_FORK_ROLE";

/// Which process of a baseline conversation a launch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagerFeedLaunchKind {
    /// The baseline itself, started under the conversation's id.
    Start,
    /// A feed turn: the baseline resumed in place, its turn answered by the
    /// proxy.
    Resume,
    /// An event's evaluation: a fork of the baseline under a new id.
    Fork,
}

impl ManagerFeedLaunchKind {
    /// The name the setting spells it with.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Resume => "resume",
            Self::Fork => "fork",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Self::Start, Self::Resume, Self::Fork]
            .into_iter()
            .find(|kind| kind.as_str() == name)
    }
}

/// One launch of a Manager baseline conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerFeedLaunch {
    /// The baseline conversation, a UUID in its canonical lowercase
    /// hyphenated spelling (the one Claude Code's requests carry as
    /// `X-Claude-Code-Session-Id`).
    pub conversation: String,
    /// Which process of the conversation this is.
    pub launch: ManagerFeedLaunchKind,
    /// Where the proxy's feed stage keeps the baseline's record; the same for
    /// every launch of one baseline. Absolute.
    pub state_dir: PathBuf,
    /// A fork's own conversation `F`, in the canonical lowercase hyphenated
    /// UUID spelling, when the host names it: Claude Code is started with
    /// `--session-id F` beside `--fork-session`, and the recorder follows
    /// `F.jsonl` as the fork's transcript. Only a `fork` names one, and never
    /// the baseline's own id. `None` keeps a launch from a host that names
    /// none as it was.
    pub fork_conversation: Option<String>,
    /// Where and how the process runs, when the Manager was launched from the
    /// command line (`launchConfig`): every process of one baseline carries the same
    /// one (`specs/Manager-Agent.md` § "The seed script", "One launch
    /// configuration"). `None` keeps a launch from a host that names none as
    /// it was: the host's fixed directory, the server's environment.
    pub launch_config: Option<ManagerLaunchConfig>,
}

/// The launch configuration a baseline and every fork of it share
/// (`specs/Manager-Agent.md` § "The seed script", "One launch
/// configuration"; `FM-AREQ4`, `FM-AREQ33`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagerLaunchConfig {
    /// The working directory (`workdir`), absolute: the launch's own, where
    /// Claude Code keeps the baseline's conversation. `None`: the host's.
    pub workdir: Option<PathBuf>,
    /// Variables the process runs with (`env`), on top of the server's agent
    /// environment; the launcher's own variables still win.
    pub env: BTreeMap<String, String>,
    /// The Manager's system prompt file (`appendSystemPromptFile`),
    /// absolute: Claude Code's `--append-system-prompt-file`.
    pub append_system_prompt_file: Option<PathBuf>,
    /// The executor that must run the process (`pinnedExecutor`), skipping
    /// executor selection: a resume or fork finds the baseline's transcript
    /// only on the host and in the directory that wrote it.
    pub pinned_executor: Option<String>,
    /// How every process of the baseline is sandboxed (`sandbox`).
    pub sandbox: ManagerSandbox,
    /// The stored account every process of the baseline runs on
    /// (`account`), as `--account` takes it: Claude Code's native fork works
    /// only on one account (`specs/Manager-Agent.md` § "The native fork
    /// works only on one account"). `None`: each launch chooses its own.
    pub account: Option<String>,
    /// The model every process of the baseline runs (`model`), as the
    /// direct launcher's `--model` takes it: the workspace's `manager.model`
    /// (`specs/Manager-Agent.md` § "The seed script", "One model"). `None`:
    /// the agent's own default.
    pub model: Option<String>,
}

/// How every process of one baseline (S and each fork of it) is sandboxed
/// (`launchConfig.sandbox`; `specs/Manager-Agent.md` § "The seed script",
/// "The sandbox"). Operator ruling 2026-12-04: the default is the local
/// sandbox with the network allowed, which remote mode needs too; a
/// launch may turn the sandbox off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ManagerSandbox {
    /// The launcher's `local` sandbox with the network allowed (`"local"`).
    #[default]
    LocalWithNetwork,
    /// No sandbox (`"none"`).
    Disabled,
}

impl ManagerSandbox {
    /// The name `launchConfig.sandbox` and `[manager_agent.seed] sandbox`
    /// spell it with.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalWithNetwork => "local",
            Self::Disabled => "none",
        }
    }

    /// The posture `name` spells, if any.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::LocalWithNetwork, Self::Disabled]
            .into_iter()
            .find(|sandbox| sandbox.as_str() == name)
    }

    /// The flags a direct launcher (`ah claude`, …) takes for this posture,
    /// ahead of the `--` that starts the agent's own arguments.
    pub fn launcher_args(self) -> Vec<String> {
        match self {
            Self::LocalWithNetwork => ["--sandbox-profile", "local", "--allow-network", "true"]
                .map(String::from)
                .to_vec(),
            Self::Disabled => vec!["--no-sandbox".to_string()],
        }
    }
}

/// Claude Code's switch that turns its model substitution off: a turn whose
/// model is refused fails instead of continuing on another model
/// (`manager.model-fallback = false`; `specs/Configuration.md` → `[manager]`
/// Section).
pub const NO_MODEL_FALLBACK_ENV: &str = "CLAUDE_CODE_NO_MODEL_FALLBACK";

/// The agent setting an unseeded Manager session's task request carries when
/// `manager.model-fallback` is `false` (`settings.modelFallback`); the
/// executor honours it only on the Manager's own launches. A seeded
/// baseline's forks carry the variable in their launch configuration's `env`
/// instead.
pub const MODEL_FALLBACK_SETTING: &str = "modelFallback";

/// The agent settings only the Manager's own launches use. A session whose
/// agent is copied from the Manager's does not get them.
pub const MANAGER_LAUNCH_SETTINGS: [&str; 2] = [SETTING_MANAGER_FEED, MODEL_FALLBACK_SETTING];

/// Take the Manager's own launch settings ([`MANAGER_LAUNCH_SETTINGS`]) out of
/// an agent's `settings`, whatever their values; every other setting stays.
pub fn remove_manager_launch_settings(settings: &mut HashMap<String, Value>) {
    for setting in MANAGER_LAUNCH_SETTINGS {
        settings.remove(setting);
    }
}

/// A variable of a Manager's launch configuration that an ordinary session
/// cannot carry and that is not known to be safe to leave out. Names the
/// variable and never its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerVariableNotDropped(pub String);

impl fmt::Display for ManagerVariableNotDropped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "settings.{SETTING_MANAGER_FEED}: the Manager's launch configuration sets the \
             variable '{}', which this session would run without",
            self.0
        )
    }
}

impl std::error::Error for ManagerVariableNotDropped {}

/// [`remove_manager_launch_settings`] for a session that goes on from the
/// Manager's as an ordinary one: a branch, or a session that joined the
/// Manager's task with its agent.
///
/// The settings add variables to the environment only through the launch
/// configuration. The ones a seeded launch always sets are the Manager's own
/// and are dropped with it. Any other was named by the workspace's
/// configuration and may be a proxy, an endpoint or a limit, so it is not
/// dropped unsaid.
///
/// # Errors
///
/// The first such variable, by name; `settings` is then unchanged.
pub fn drop_manager_launch_settings(
    settings: &mut HashMap<String, Value>,
) -> Result<(), ManagerVariableNotDropped> {
    let configured = settings
        .get(SETTING_MANAGER_FEED)
        .and_then(|feed| feed.get("launchConfig"))
        .and_then(|config| config.get("env"))
        .and_then(Value::as_object);
    if let Some(name) = configured
        .into_iter()
        .flat_map(serde_json::Map::keys)
        .find(|name| !is_managers_own_variable(name))
    {
        return Err(ManagerVariableNotDropped(name.clone()));
    }
    remove_manager_launch_settings(settings);
    Ok(())
}

/// Whether a launch configuration's variable `name` is one every seeded launch
/// sets for the Manager itself (`ah manager tui`) or the host adds to a fork.
fn is_managers_own_variable(name: &str) -> bool {
    use crate::manager_seed::{ALWAYS_INHERITED_ENV, SEED_AGENT_ENV};
    name == MANAGER_FORK_ROLE_ENV
        || name == NO_MODEL_FALLBACK_ENV
        || ALWAYS_INHERITED_ENV.contains(&name)
        || SEED_AGENT_ENV.iter().any(|(own, _)| *own == name)
}

/// Whether `name` can be an environment variable's name.
fn is_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl ManagerLaunchConfig {
    /// The configuration from its JSON form (`launchConfig`), validated.
    ///
    /// # Errors
    ///
    /// The part that is not usable ([`ManagerFeedLaunchError::InvalidLaunchConfig`]).
    pub fn from_value(value: &Value) -> Result<Self, ManagerFeedLaunchError> {
        let bad = |what: &'static str| ManagerFeedLaunchError::InvalidLaunchConfig(what);
        let object = value.as_object().ok_or(bad("must be an object"))?;
        for key in object.keys() {
            if ![
                "workdir",
                "env",
                "appendSystemPromptFile",
                "pinnedExecutor",
                "sandbox",
                "account",
                "model",
            ]
            .contains(&key.as_str())
            {
                return Err(bad("has an unknown key"));
            }
        }
        let path = |key: &str, what: &'static str| -> Result<Option<PathBuf>, _> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => value
                    .as_str()
                    .map(PathBuf::from)
                    .filter(|path| crate::manager_feed::is_normal_state_dir(path))
                    .map(Some)
                    .ok_or(bad(what)),
            }
        };
        let workdir = path("workdir", "workdir must be an absolute path")?;
        let append_system_prompt_file = path(
            "appendSystemPromptFile",
            "appendSystemPromptFile must be an absolute path",
        )?;
        let mut env = BTreeMap::new();
        match object.get("env") {
            None | Some(Value::Null) => {}
            Some(Value::Object(vars)) => {
                for (name, value) in vars {
                    let value = value.as_str().ok_or(bad("env values must be strings"))?;
                    if !is_env_name(name) || value.contains('\0') {
                        return Err(bad("env holds an invalid variable"));
                    }
                    env.insert(name.clone(), value.to_string());
                }
            }
            Some(_) => return Err(bad("env must be an object")),
        }
        let pinned_executor = match object.get("pinnedExecutor") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or(bad("pinnedExecutor must be a non-empty string"))?
                    .to_string(),
            ),
        };
        let sandbox = match object.get("sandbox") {
            None | Some(Value::Null) => ManagerSandbox::default(),
            Some(value) => value
                .as_str()
                .and_then(ManagerSandbox::parse)
                .ok_or(bad("sandbox must be \"local\" or \"none\""))?,
        };
        let account = match object.get("account") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|name| !name.trim().is_empty() && !name.contains('\0'))
                    .ok_or(bad("account must be a non-empty string"))?
                    .to_string(),
            ),
        };
        let model = match object.get("model") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|name| !name.trim().is_empty() && !name.contains('\0'))
                    .ok_or(bad("model must be a non-empty string"))?
                    .to_string(),
            ),
        };
        Ok(Self {
            workdir,
            env,
            append_system_prompt_file,
            pinned_executor,
            sandbox,
            account,
            model,
        })
    }

    /// Its JSON form (`launchConfig`).
    pub fn to_value(&self) -> Value {
        let mut value = serde_json::json!({});
        if let Some(workdir) = &self.workdir {
            value["workdir"] = Value::String(workdir.to_string_lossy().into_owned());
        }
        if !self.env.is_empty() {
            value["env"] = serde_json::to_value(&self.env).unwrap_or(Value::Null);
        }
        if let Some(file) = &self.append_system_prompt_file {
            value["appendSystemPromptFile"] = Value::String(file.to_string_lossy().into_owned());
        }
        if let Some(executor) = &self.pinned_executor {
            value["pinnedExecutor"] = Value::String(executor.clone());
        }
        value["sandbox"] = Value::String(self.sandbox.as_str().to_string());
        if let Some(account) = &self.account {
            value["account"] = Value::String(account.clone());
        }
        if let Some(model) = &self.model {
            value["model"] = Value::String(model.clone());
        }
        value
    }
}

/// Why a `managerFeed` setting cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerFeedLaunchError {
    /// The setting is not an object.
    NotAnObject,
    /// `conversation` is missing or not a UUID.
    InvalidConversation,
    /// `launch` is missing or not one of `start`, `resume`, `fork`.
    InvalidLaunch,
    /// `stateDir` is missing, empty or not absolute.
    InvalidStateDir,
    /// `forkConversation` is not a UUID, is the baseline's own id, or is on a
    /// launch that is not a fork.
    InvalidForkConversation,
    /// `launchConfig` is not a usable launch configuration; says which part.
    InvalidLaunchConfig(&'static str),
}

impl fmt::Display for ManagerFeedLaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self {
            Self::InvalidLaunchConfig(what) => {
                return write!(f, "settings.{SETTING_MANAGER_FEED}: launchConfig: {what}");
            }
            Self::NotAnObject => "must be an object",
            Self::InvalidConversation => "conversation must be a UUID",
            Self::InvalidLaunch => "launch must be one of start, resume, fork",
            Self::InvalidStateDir => "stateDir must be an absolute path",
            Self::InvalidForkConversation => {
                "forkConversation must be a UUID other than the conversation, on a fork only"
            }
        };
        write!(f, "settings.{SETTING_MANAGER_FEED}: {what}")
    }
}

impl std::error::Error for ManagerFeedLaunchError {}

impl ManagerFeedLaunch {
    /// The entry's `managerFeed` setting, `None` when it has none (or it is
    /// `null`).
    ///
    /// # Errors
    ///
    /// A setting that is present but unusable ([`ManagerFeedLaunchError`]).
    pub fn from_settings(
        settings: &HashMap<String, Value>,
    ) -> Result<Option<Self>, ManagerFeedLaunchError> {
        let Some(value) = settings.get(SETTING_MANAGER_FEED).filter(|value| !value.is_null())
        else {
            return Ok(None);
        };
        let object = value.as_object().ok_or(ManagerFeedLaunchError::NotAnObject)?;
        let conversation = object
            .get("conversation")
            .and_then(Value::as_str)
            .and_then(canonical_uuid)
            .ok_or(ManagerFeedLaunchError::InvalidConversation)?;
        let launch = object
            .get("launch")
            .and_then(Value::as_str)
            .and_then(ManagerFeedLaunchKind::parse)
            .ok_or(ManagerFeedLaunchError::InvalidLaunch)?;
        let state_dir = object
            .get("stateDir")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .filter(|dir| crate::manager_feed::is_normal_state_dir(dir))
            .ok_or(ManagerFeedLaunchError::InvalidStateDir)?;
        let fork_conversation = match object.get("forkConversation") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .and_then(canonical_uuid)
                    // Only a fork runs under a conversation of its own, and
                    // it is never the baseline's: Claude Code would refuse a
                    // `--session-id` it already holds, and the recorder would
                    // look for the baseline's transcript as the fork's.
                    .filter(|fork| launch == ManagerFeedLaunchKind::Fork && *fork != conversation)
                    .ok_or(ManagerFeedLaunchError::InvalidForkConversation)?,
            ),
        };
        let launch_config = match object.get("launchConfig") {
            None | Some(Value::Null) => None,
            Some(value) => Some(ManagerLaunchConfig::from_value(value)?),
        };
        Ok(Some(Self {
            conversation,
            launch,
            state_dir,
            fork_conversation,
            launch_config,
        }))
    }

    /// The value the host sets the setting to.
    pub fn to_setting(&self) -> Value {
        let mut setting = serde_json::json!({
            "conversation": self.conversation,
            "launch": self.launch.as_str(),
            "stateDir": self.state_dir.to_string_lossy(),
        });
        // Absent rather than `null` when there is none, so a setting without
        // one reads exactly as it did before forks named their own.
        if let Some(fork) = &self.fork_conversation {
            setting["forkConversation"] = Value::String(fork.clone());
        }
        if let Some(launch) = &self.launch_config {
            setting["launchConfig"] = launch.to_value();
        }
        setting
    }

    /// The proxy feed stage's configuration for this launch: `start` and
    /// `resume` are the baseline (a resume is always a feed turn the proxy
    /// answers), `fork` is a fork of it. The conversation, the fork's own
    /// conversation and the state directory carry over; the margin and
    /// warming keep the spec's defaults.
    ///
    /// # Errors
    ///
    /// The spec's own validation, which the setting's checks already satisfy.
    pub fn to_feed_spec(
        &self,
    ) -> Result<crate::manager_feed::ManagerFeedSpec, crate::manager_feed::InvalidManagerFeedSpec>
    {
        use crate::manager_feed::{DEFAULT_FORK_MARGIN_BLOCKS, ManagerFeedRole, ManagerFeedSpec};
        ManagerFeedSpec {
            role: match self.launch {
                ManagerFeedLaunchKind::Start | ManagerFeedLaunchKind::Resume => {
                    ManagerFeedRole::Baseline
                }
                ManagerFeedLaunchKind::Fork => ManagerFeedRole::Fork,
            },
            baseline_conversation: self.conversation.clone(),
            fork_conversation: self.fork_conversation.clone(),
            state_dir: self.state_dir.clone(),
            fork_margin_blocks: DEFAULT_FORK_MARGIN_BLOCKS,
            never_warm: false,
            seed: None,
        }
        .validated()
    }

    /// Claude Code's own arguments for this launch, after the launcher's
    /// `--`, so they reach the agent as passthrough
    /// (`specs/CLI/direct-launchers.md`). They must come last on the
    /// launcher's command line.
    ///
    /// `resume_selection` renders the words that resume the conversation it
    /// is given. The caller passes the recovery capability registry's
    /// rendering of Claude Code's resume recipe (`ah_recovery_capability`,
    /// `ResumeRecipe::passthrough_args`), the one spelling of a Claude Code
    /// resume (`specs/Agent-Session-Supervision.md` §6, "argument
    /// construction"); this crate sits below the registry and cannot call it.
    /// `resume` is exactly that selection and `fork` adds `--fork-session`,
    /// then `--session-id F` when it names its own conversation `F`; `start`
    /// does not call it.
    ///
    /// # Errors
    ///
    /// Whatever `resume_selection` returns for the conversation.
    pub fn cli_args<E>(
        &self,
        resume_selection: impl FnOnce(&str) -> Result<Vec<String>, E>,
    ) -> Result<Vec<String>, E> {
        let mut args = vec!["--".to_string()];
        match self.launch {
            ManagerFeedLaunchKind::Start => {
                args.extend(["--session-id".to_string(), self.conversation.clone()]);
            }
            ManagerFeedLaunchKind::Resume => args.extend(resume_selection(&self.conversation)?),
            ManagerFeedLaunchKind::Fork => {
                args.extend(resume_selection(&self.conversation)?);
                args.push("--fork-session".to_string());
                // Claude Code takes `--session-id` beside a resume only with
                // `--fork-session`, as the new conversation's id. The
                // launcher pins this id rather than one of its own
                // (`ah_agents::passthrough_args::claude_own_conversation_id`).
                if let Some(fork) = &self.fork_conversation {
                    args.extend(["--session-id".to_string(), fork.clone()]);
                }
            }
        }
        if let Some(file) = self
            .launch_config
            .as_ref()
            .and_then(|launch| launch.append_system_prompt_file.as_ref())
        {
            args.extend([
                "--append-system-prompt-file".to_string(),
                file.to_string_lossy().into_owned(),
            ]);
        }
        Ok(args)
    }

    /// The executor every process of this baseline must run on, when its
    /// launch configuration pins one: placement uses it verbatim and skips
    /// executor selection.
    pub fn pinned_executor(&self) -> Option<&str> {
        self.launch_config.as_ref()?.pinned_executor.as_deref()
    }

    /// How the process is sandboxed, when the launch configuration says
    /// (every launch configuration does: its default is
    /// [`ManagerSandbox::LocalWithNetwork`]). `None` without one: the host's
    /// own Manager launches as it always did.
    pub fn sandbox(&self) -> Option<ManagerSandbox> {
        self.launch_config.as_ref().map(|launch| launch.sandbox)
    }

    /// The stored account its launch configuration pins every process to,
    /// if any.
    pub fn account(&self) -> Option<&str> {
        self.launch_config.as_ref()?.account.as_deref()
    }

    /// The model its launch configuration runs every process on, if any.
    pub fn model(&self) -> Option<&str> {
        self.launch_config.as_ref()?.model.as_deref()
    }

    /// The working directory its launch configuration names, if any.
    pub fn workdir(&self) -> Option<&std::path::Path> {
        self.launch_config.as_ref()?.workdir.as_deref()
    }

    /// The variables its launch configuration adds to the process's
    /// environment, in name order.
    pub fn launch_env(&self) -> impl Iterator<Item = (&str, &str)> {
        self.launch_config
            .iter()
            .flat_map(|launch| launch.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
    }
}

/// `id` in the canonical lowercase hyphenated UUID spelling (8-4-4-4-12 hex
/// digits), `None` when it is spelled any other way. Kept here rather than
/// taken from the `uuid` crate, which this crate does not otherwise need.
fn canonical_uuid(id: &str) -> Option<String> {
    let groups: Vec<&str> = id.split('-').collect();
    let shaped = groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, len)| {
            group.len() == len && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
    shaped.then(|| id.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";

    fn settings(value: Value) -> HashMap<String, Value> {
        HashMap::from([(SETTING_MANAGER_FEED.to_string(), value)])
    }

    /// Claude Code's resume of `id` as the recovery capability registry
    /// renders it today. The registry is above this crate, so the REST
    /// server's tests check its real rendering
    /// (`task_executor_manager_feed_resume_is_the_registry_recipe`).
    fn claude_resume(id: &str) -> Result<Vec<String>, std::convert::Infallible> {
        Ok(vec!["--resume".to_string(), id.to_string()])
    }

    fn expected_args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    /// Each launch kind renders the Claude Code arguments of its process,
    /// after the launcher's `--`, and survives the setting's round trip.
    #[test]
    fn each_launch_names_its_process_of_the_conversation() {
        for (launch, expected) in [
            ("start", vec!["--", "--session-id", ID]),
            ("resume", vec!["--", "--resume", ID]),
            ("fork", vec!["--", "--resume", ID, "--fork-session"]),
        ] {
            let parsed = ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
                "conversation": ID.to_uppercase(),
                "launch": launch,
                "stateDir": "/var/lib/ah/manager-feed",
            })))
            .unwrap()
            .expect("a setting");
            assert_eq!(
                parsed.cli_args(claude_resume),
                Ok(expected_args(&expected)),
                "{launch}"
            );
            assert_eq!(parsed.conversation, ID, "the canonical spelling");
            let again = ManagerFeedLaunch::from_settings(&settings(parsed.to_setting()))
                .unwrap()
                .unwrap();
            assert_eq!(again, parsed, "{launch}");
        }
    }

    /// `resume` is exactly the selection the caller renders and `fork` is
    /// that selection plus `--fork-session`, whatever the selection spells;
    /// `start` never asks for one. A selection that fails fails the launch's
    /// arguments, so no launch goes out without the conversation it names.
    #[test]
    fn the_resume_selection_is_the_callers_rendering() {
        let launch = |kind: &str| {
            ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
                "conversation": ID, "launch": kind, "stateDir": "/state",
            })))
            .unwrap()
            .unwrap()
        };
        let other = |id: &str| -> Result<Vec<String>, ()> {
            Ok(vec!["--pick".to_string(), format!("<{id}>")])
        };
        let picked = format!("<{ID}>");
        assert_eq!(
            launch("resume").cli_args(other),
            Ok(expected_args(&["--", "--pick", &picked]))
        );
        assert_eq!(
            launch("fork").cli_args(other),
            Ok(expected_args(&["--", "--pick", &picked, "--fork-session"]))
        );
        let unused = |_: &str| -> Result<Vec<String>, ()> { panic!("start renders no resume") };
        assert_eq!(
            launch("start").cli_args(unused),
            Ok(expected_args(&["--", "--session-id", ID]))
        );
        let failing = |_: &str| -> Result<Vec<String>, &str> { Err("no recipe") };
        assert_eq!(launch("resume").cli_args(failing), Err("no recipe"));
        assert_eq!(launch("fork").cli_args(failing), Err("no recipe"));
    }

    /// The launch maps to the proxy's spec: start and resume are the
    /// baseline, fork is the fork, the conversation and the state directory
    /// carry over, and the margin and warming stay the spec's defaults.
    #[test]
    fn each_launch_maps_to_the_proxy_feed_spec() {
        use crate::manager_feed::{DEFAULT_FORK_MARGIN_BLOCKS, ManagerFeedRole};
        for (launch, role) in [
            ("start", ManagerFeedRole::Baseline),
            ("resume", ManagerFeedRole::Baseline),
            ("fork", ManagerFeedRole::Fork),
        ] {
            let parsed = ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
                "conversation": ID.to_uppercase(),
                "launch": launch,
                "stateDir": "/var/lib/ah/manager-feed/conv",
            })))
            .unwrap()
            .unwrap();
            let spec = parsed.to_feed_spec().expect("a valid spec");
            assert_eq!(spec.role, role, "{launch}");
            assert_eq!(spec.baseline_conversation, ID, "{launch}");
            assert_eq!(
                spec.state_dir,
                std::path::PathBuf::from("/var/lib/ah/manager-feed/conv"),
                "{launch}"
            );
            assert_eq!(spec.fork_margin_blocks, DEFAULT_FORK_MARGIN_BLOCKS);
            assert!(!spec.never_warm);
        }
    }

    /// A state directory with a `..` segment is refused where the setting is
    /// read, so task creation and the launch share the one check.
    #[test]
    fn a_state_dir_with_a_parent_segment_is_refused() {
        for dir in ["/state/../etc", "/state/..", "/../state"] {
            let setting = settings(serde_json::json!({
                "conversation": ID, "launch": "start", "stateDir": dir,
            }));
            assert_eq!(
                ManagerFeedLaunch::from_settings(&setting),
                Err(ManagerFeedLaunchError::InvalidStateDir),
                "{dir}"
            );
        }
    }

    /// The fork's own conversation F, as the host picks it.
    const FORK: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";

    /// A fork that names its own conversation F renders `--session-id F`
    /// after `--fork-session`, carries F into the proxy's spec, and keeps F
    /// through the setting's round trip. A fork that names none (a host from
    /// before forks named theirs) renders and round-trips as it did, with no
    /// `forkConversation` in its setting; a `null` one is none.
    #[test]
    fn a_fork_names_its_own_conversation_or_none() {
        let named = ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
            "conversation": ID, "launch": "fork", "stateDir": "/state",
            "forkConversation": FORK.to_uppercase(),
        })))
        .unwrap()
        .expect("a setting");
        assert_eq!(
            named.fork_conversation.as_deref(),
            Some(FORK),
            "the canonical spelling"
        );
        assert_eq!(
            named.cli_args(claude_resume),
            Ok(expected_args(&[
                "--",
                "--resume",
                ID,
                "--fork-session",
                "--session-id",
                FORK
            ]))
        );
        assert_eq!(named.to_setting()["forkConversation"], FORK);
        assert_eq!(
            ManagerFeedLaunch::from_settings(&settings(named.to_setting())),
            Ok(Some(named.clone())),
            "F survives the setting's round trip"
        );
        assert_eq!(
            named.to_feed_spec().expect("a valid spec").fork_conversation.as_deref(),
            Some(FORK),
            "the launcher's feed spec names F"
        );

        for unnamed in [
            serde_json::json!({ "conversation": ID, "launch": "fork", "stateDir": "/state" }),
            serde_json::json!({
                "conversation": ID, "launch": "fork", "stateDir": "/state",
                "forkConversation": null,
            }),
        ] {
            let unnamed = ManagerFeedLaunch::from_settings(&settings(unnamed))
                .unwrap()
                .expect("a setting");
            assert_eq!(unnamed.fork_conversation, None);
            assert_eq!(
                unnamed.cli_args(claude_resume),
                Ok(expected_args(&["--", "--resume", ID, "--fork-session"]))
            );
            assert!(
                unnamed.to_setting().get("forkConversation").is_none(),
                "{}",
                unnamed.to_setting()
            );
            assert_eq!(
                ManagerFeedLaunch::from_settings(&settings(unnamed.to_setting())),
                Ok(Some(unnamed.clone()))
            );
            assert_eq!(unnamed.to_feed_spec().unwrap().fork_conversation, None);
        }
    }

    /// Only a fork names a conversation of its own, and never the baseline's
    /// (Claude Code refuses a `--session-id` it already holds); one that is
    /// not a UUID is refused like the conversation.
    #[test]
    fn a_fork_conversation_is_refused_off_a_fork_or_when_not_its_own() {
        for (launch, fork) in [
            ("start", serde_json::json!(FORK)),
            ("resume", serde_json::json!(FORK)),
            ("fork", serde_json::json!(ID)),
            ("fork", serde_json::json!(ID.to_uppercase())),
            ("fork", serde_json::json!("not-an-id")),
            ("fork", serde_json::json!("--session-id")),
            ("fork", serde_json::json!(7)),
        ] {
            let setting = settings(serde_json::json!({
                "conversation": ID, "launch": launch, "stateDir": "/state",
                "forkConversation": fork,
            }));
            assert_eq!(
                ManagerFeedLaunch::from_settings(&setting),
                Err(ManagerFeedLaunchError::InvalidForkConversation),
                "{launch} {fork}"
            );
        }
        assert!(
            ManagerFeedLaunchError::InvalidForkConversation
                .to_string()
                .starts_with("settings.managerFeed: forkConversation")
        );
    }

    #[test]
    fn no_setting_is_no_baseline_launch() {
        assert_eq!(ManagerFeedLaunch::from_settings(&HashMap::new()), Ok(None));
        assert_eq!(
            ManagerFeedLaunch::from_settings(&settings(Value::Null)),
            Ok(None)
        );
    }

    /// A setting that is present but unusable is refused, saying which part:
    /// it is never launched as an ordinary session.
    #[test]
    fn an_unusable_setting_is_refused() {
        let good = || {
            serde_json::json!({
                "conversation": ID, "launch": "fork", "stateDir": "/state",
            })
        };
        let with = |key: &str, value: Value| {
            let mut setting = good();
            setting[key] = value;
            settings(setting)
        };
        for (setting, error) in [
            (
                settings(serde_json::json!("fork")),
                ManagerFeedLaunchError::NotAnObject,
            ),
            (
                with("conversation", serde_json::json!("not-an-id")),
                ManagerFeedLaunchError::InvalidConversation,
            ),
            (
                with("conversation", serde_json::json!("--fork-session")),
                ManagerFeedLaunchError::InvalidConversation,
            ),
            (
                with("launch", serde_json::json!("continue")),
                ManagerFeedLaunchError::InvalidLaunch,
            ),
            (
                with("launch", serde_json::json!(1)),
                ManagerFeedLaunchError::InvalidLaunch,
            ),
            (
                with("stateDir", serde_json::json!("relative/dir")),
                ManagerFeedLaunchError::InvalidStateDir,
            ),
            (
                with("stateDir", Value::Null),
                ManagerFeedLaunchError::InvalidStateDir,
            ),
        ] {
            assert_eq!(
                ManagerFeedLaunch::from_settings(&setting),
                Err(error.clone()),
                "{setting:?}"
            );
            assert!(error.to_string().starts_with("settings.managerFeed: "));
        }
    }

    /// A launch configuration survives the setting's round trip, adds its
    /// system prompt file after the agent's own arguments, and names its
    /// directory, variables and pinned executor.
    #[test]
    fn a_launch_configuration_round_trips_and_renders() {
        let setting = settings(serde_json::json!({
            "conversation": ID, "launch": "fork", "stateDir": "/state",
            "forkConversation": FORK,
            "launchConfig": {
                "workdir": "/home/op/dotfiles",
                "env": { "PATH": "/tools/bin:/usr/bin", "SSH_AUTH_SOCK": "/run/a.sock" },
                "appendSystemPromptFile": "/state/system-prompt.md",
                "pinnedExecutor": "exec-1",
            },
        }));
        let launch = ManagerFeedLaunch::from_settings(&setting).unwrap().unwrap();
        assert_eq!(
            launch.workdir(),
            Some(std::path::Path::new("/home/op/dotfiles"))
        );
        assert_eq!(launch.pinned_executor(), Some("exec-1"));
        assert_eq!(
            launch.launch_env().collect::<Vec<_>>(),
            vec![
                ("PATH", "/tools/bin:/usr/bin"),
                ("SSH_AUTH_SOCK", "/run/a.sock")
            ]
        );
        assert_eq!(
            launch.cli_args(claude_resume),
            Ok(expected_args(&[
                "--",
                "--resume",
                ID,
                "--fork-session",
                "--session-id",
                FORK,
                "--append-system-prompt-file",
                "/state/system-prompt.md",
            ]))
        );
        assert_eq!(
            ManagerFeedLaunch::from_settings(&settings(launch.to_setting())),
            Ok(Some(launch.clone()))
        );
        let none = ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
            "conversation": ID, "launch": "start", "stateDir": "/state",
        })))
        .unwrap()
        .unwrap();
        assert_eq!(none.launch_config, None);
        assert!(none.to_setting().get("launchConfig").is_none());
        assert_eq!(none.pinned_executor(), None);
        assert_eq!(none.launch_env().count(), 0);
    }

    /// An ordinary session that goes on from the Manager's loses the two
    /// settings and keeps every other. The variables a seeded launch always
    /// sets go with them; one the workspace's configuration named is refused
    /// by its name, never with its value, and nothing is dropped.
    #[test]
    fn the_managers_settings_are_dropped_unless_a_variable_would_be_lost() {
        let with_env = |env: Value| {
            HashMap::from([
                ("account".to_string(), serde_json::json!("work")),
                (MODEL_FALLBACK_SETTING.to_string(), serde_json::json!(false)),
                (
                    SETTING_MANAGER_FEED.to_string(),
                    serde_json::json!({
                        "conversation": ID, "launch": "fork", "stateDir": "/state",
                        "launchConfig": { "env": env },
                    }),
                ),
            ])
        };
        let mut own = with_env(serde_json::json!({
            "PATH": "/bin",
            "SSH_AUTH_SOCK": "/run/agent",
            "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS": "1",
            NO_MODEL_FALLBACK_ENV: "1",
            MANAGER_FORK_ROLE_ENV: "event",
        }));
        assert_eq!(drop_manager_launch_settings(&mut own), Ok(()));
        assert_eq!(
            own,
            HashMap::from([("account".to_string(), serde_json::json!("work"))])
        );

        let mut configured = with_env(serde_json::json!({
            "PATH": "/bin",
            "HTTPS_PROXY": "http://user:password@proxy.test",
        }));
        let before = configured.clone();
        let refusal = drop_manager_launch_settings(&mut configured)
            .expect_err("a configured variable is not dropped unsaid")
            .to_string();
        assert!(refusal.contains("'HTTPS_PROXY'"), "{refusal}");
        assert!(refusal.contains("settings.managerFeed"), "{refusal}");
        assert!(!refusal.contains("password"), "{refusal}");
        assert_eq!(configured, before);
    }

    /// A launch configuration that is not usable is refused, saying which
    /// part, so no Manager process starts somewhere other than named.
    #[test]
    fn an_unusable_launch_configuration_is_refused() {
        for config in [
            serde_json::json!("dotfiles"),
            serde_json::json!({ "workdir": "relative" }),
            serde_json::json!({ "workdir": "/a/../b" }),
            serde_json::json!({ "appendSystemPromptFile": "prompt.md" }),
            serde_json::json!({ "env": { "1BAD": "x" } }),
            serde_json::json!({ "env": { "A=B": "x" } }),
            serde_json::json!({ "env": { "PATH": 7 } }),
            serde_json::json!({ "env": ["PATH"] }),
            serde_json::json!({ "pinnedExecutor": "" }),
            serde_json::json!({ "cwd": "/x" }),
            serde_json::json!({ "sandbox": "seatbelt" }),
            serde_json::json!({ "sandbox": false }),
        ] {
            let setting = settings(serde_json::json!({
                "conversation": ID, "launch": "start", "stateDir": "/state",
                "launchConfig": config,
            }));
            let error = ManagerFeedLaunch::from_settings(&setting).unwrap_err();
            assert!(
                matches!(error, ManagerFeedLaunchError::InvalidLaunchConfig(_)),
                "{config}: {error:?}"
            );
            assert!(error.to_string().starts_with("settings.managerFeed: launchConfig: "));
        }
    }

    /// A launch configuration without `sandbox` is sandboxed locally with the
    /// network allowed (operator ruling 2026-12-04); `"none"` turns the
    /// sandbox off; each posture survives the round trip and renders as the
    /// direct launcher's flags.
    #[test]
    fn the_sandbox_defaults_to_local_with_the_network() {
        let launch = |config: serde_json::Value| {
            ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
                "conversation": ID, "launch": "start", "stateDir": "/state",
                "launchConfig": config,
            })))
            .unwrap()
            .unwrap()
        };
        let default = launch(serde_json::json!({ "workdir": "/w" }));
        assert_eq!(default.sandbox(), Some(ManagerSandbox::LocalWithNetwork));
        assert_eq!(default.to_setting()["launchConfig"]["sandbox"], "local");
        assert_eq!(
            ManagerSandbox::LocalWithNetwork.launcher_args(),
            ["--sandbox-profile", "local", "--allow-network", "true"]
        );
        let off = launch(serde_json::json!({ "workdir": "/w", "sandbox": "none" }));
        assert_eq!(off.sandbox(), Some(ManagerSandbox::Disabled));
        assert_eq!(
            ManagerFeedLaunch::from_settings(&settings(off.to_setting())),
            Ok(Some(off.clone()))
        );
        assert_eq!(ManagerSandbox::Disabled.launcher_args(), ["--no-sandbox"]);
        let none = ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
            "conversation": ID, "launch": "start", "stateDir": "/state",
        })))
        .unwrap()
        .unwrap();
        assert_eq!(none.sandbox(), None);
    }

    /// A launch configuration may pin every process of the baseline to one
    /// stored account (`account`), which survives the round trip; an empty
    /// name is refused, and a configuration without one pins nothing.
    #[test]
    fn a_launch_configuration_may_pin_one_account() {
        let launch = |config: serde_json::Value| {
            ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
                "conversation": ID, "launch": "fork", "stateDir": "/state",
                "launchConfig": config,
            })))
        };
        let pinned = launch(serde_json::json!({ "workdir": "/w", "account": "work_a" }))
            .unwrap()
            .unwrap();
        assert_eq!(pinned.account(), Some("work_a"));
        assert_eq!(pinned.to_setting()["launchConfig"]["account"], "work_a");
        assert_eq!(
            ManagerFeedLaunch::from_settings(&settings(pinned.to_setting())),
            Ok(Some(pinned.clone()))
        );
        let unpinned = launch(serde_json::json!({ "workdir": "/w" })).unwrap().unwrap();
        assert_eq!(unpinned.account(), None);
        assert!(unpinned.to_setting()["launchConfig"].get("account").is_none());
        for bad in [
            serde_json::json!(""),
            serde_json::json!(" "),
            serde_json::json!(7),
        ] {
            assert_eq!(
                launch(serde_json::json!({ "workdir": "/w", "account": bad })),
                Err(ManagerFeedLaunchError::InvalidLaunchConfig(
                    "account must be a non-empty string"
                ))
            );
        }
    }

    /// A launch configuration may name the model every process of the
    /// baseline runs (`model`, the workspace's `manager.model`), which
    /// survives the round trip; an empty name is refused, and a configuration
    /// without one names none.
    #[test]
    fn a_launch_configuration_may_name_one_model() {
        let launch = |config: serde_json::Value| {
            ManagerFeedLaunch::from_settings(&settings(serde_json::json!({
                "conversation": ID, "launch": "fork", "stateDir": "/state",
                "launchConfig": config,
            })))
        };
        let named = launch(serde_json::json!({ "workdir": "/w", "model": "opus" }))
            .unwrap()
            .unwrap();
        assert_eq!(named.model(), Some("opus"));
        assert_eq!(named.to_setting()["launchConfig"]["model"], "opus");
        assert_eq!(
            ManagerFeedLaunch::from_settings(&settings(named.to_setting())),
            Ok(Some(named.clone()))
        );
        let unnamed = launch(serde_json::json!({ "workdir": "/w" })).unwrap().unwrap();
        assert_eq!(unnamed.model(), None);
        assert!(unnamed.to_setting()["launchConfig"].get("model").is_none());
        for bad in [
            serde_json::json!(""),
            serde_json::json!(" "),
            serde_json::json!(7),
        ] {
            assert_eq!(
                launch(serde_json::json!({ "workdir": "/w", "model": bad })),
                Err(ManagerFeedLaunchError::InvalidLaunchConfig(
                    "model must be a non-empty string"
                ))
            );
        }
    }
}
