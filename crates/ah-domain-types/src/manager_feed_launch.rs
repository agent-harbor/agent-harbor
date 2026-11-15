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
            .filter(|dir| dir.is_absolute())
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

    /// Claude Code's own arguments for this launch, after the launcher's
    /// `--`, so they reach the agent as passthrough
    /// (`specs/CLI/direct-launchers.md`). They must come last on the
    /// launcher's command line.
    pub fn cli_args(&self) -> Vec<String> {
        let mut args = vec!["--".to_string()];
        match self.launch {
            ManagerFeedLaunchKind::Start => {
                args.extend(["--session-id".to_string(), self.conversation.clone()]);
            }
            ManagerFeedLaunchKind::Resume => {
                args.extend(["--resume".to_string(), self.conversation.clone()]);
            }
            ManagerFeedLaunchKind::Fork => args.extend([
                "--resume".to_string(),
                self.conversation.clone(),
                "--fork-session".to_string(),
            ]),
        }
        args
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
            assert_eq!(parsed.cli_args(), expected, "{launch}");
            assert_eq!(parsed.conversation, ID, "the canonical spelling");
            let again = ManagerFeedLaunch::from_settings(&settings(parsed.to_setting()))
                .unwrap()
                .unwrap();
            assert_eq!(again, parsed, "{launch}");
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
