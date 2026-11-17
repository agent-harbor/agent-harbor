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
//! The `--resume S` of `resume` and `fork` is Claude Code's resume recipe in
//! the recovery capability registry, which the caller renders
//! ([`ManagerFeedLaunch::cli_args`]).
//!
//! The setting is the Manager's own: only a launch whose caller is `manager`
//! may carry it, and only for Claude Code, the one agent this mechanism is
//! decided for. Like [`crate::launch_account`], the functions here are pure so
//! the REST server's validation, its launcher and the tests read one rule.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use serde_json::Value;

/// The `settings` key the Manager host names a baseline launch with.
pub const SETTING_MANAGER_FEED: &str = "managerFeed";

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
}

impl fmt::Display for ManagerFeedLaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self {
            Self::NotAnObject => "must be an object",
            Self::InvalidConversation => "conversation must be a UUID",
            Self::InvalidLaunch => "launch must be one of start, resume, fork",
            Self::InvalidStateDir => "stateDir must be an absolute path",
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
        Ok(Some(Self {
            conversation,
            launch,
            state_dir,
        }))
    }

    /// The value the host sets the setting to.
    pub fn to_setting(&self) -> Value {
        serde_json::json!({
            "conversation": self.conversation,
            "launch": self.launch.as_str(),
            "stateDir": self.state_dir.to_string_lossy(),
        })
    }

    /// The proxy feed stage's configuration for this launch: `start` and
    /// `resume` are the baseline (a resume is always a feed turn the proxy
    /// answers), `fork` is a fork of it. The conversation and the state
    /// directory carry over; the margin and warming keep the spec's defaults.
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
            state_dir: self.state_dir.clone(),
            fork_margin_blocks: DEFAULT_FORK_MARGIN_BLOCKS,
            never_warm: false,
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
    /// `resume` is exactly that selection and `fork` adds `--fork-session`;
    /// `start` does not call it.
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
            }
        }
        Ok(args)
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
}
