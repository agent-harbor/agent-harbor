// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A debug-build-only grant service for the tests of `ah health` and the fix
//! actions, read from a JSON script named by `AH_TEST_HEALTH_FAKE_GRANTS`
//! (`specs/CLI/repo.md` § "Test strategy for `ah health`").
//!
//! Justification (the mock rule): a real grant prompt cannot be raised,
//! answered or reset in CI, a daemon cannot be made to hold or lose a grant on
//! demand, and the tests must run on Linux. The fake replaces only the OS-facing
//! calls: the daemon's grant snapshot, the daemon's start and stop, the request
//! the daemon makes, and the System Settings opener. Everything else is the
//! production code: the checks, the fix logic, the exit statuses and the JSON.
//! Every call the fake receives is appended to the script's `calls_log` as one
//! JSON line, so a test can assert what was (not) asked of the daemon.
//!
//! Like `proxy_trust::test_seam`, the fake is compiled only with
//! `debug_assertions`: a release build cannot be pointed at fake grants.
//!
//! The script (every field optional):
//!
//! ```json
//! {
//!   "daemon": "running" | "not-running" | "unreachable",
//!   "build": "same" | "other",
//!   "launchd": true,
//!   "holder": "Agent Harbor",
//!   "accessibility": "granted" | "denied" | "not-determined",
//!   "screen_recording": "granted" | "denied" | "not-determined",
//!   "on_request": { "accessibility": "prompt-raised" | "already-granted" | "os-suppressed" | "failed" },
//!   "granted_on_prompt": ["accessibility"],
//!   "calls_log": "/path/to/calls.jsonl"
//! }
//! ```

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ah_core::desktop_input::{Grant, GrantSnapshot, GrantState, RequestOutcome};
use async_trait::async_trait;
use serde::Deserialize;

use super::grants::{DaemonBuild, GrantRead, GrantService};

/// The environment variable that names the script.
pub const SCRIPT_ENV: &str = "AH_TEST_HEALTH_FAKE_GRANTS";

/// The script path from the environment, when set.
pub fn script_path_from_env() -> Option<PathBuf> {
    std::env::var_os(SCRIPT_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    daemon: Option<String>,
    build: Option<String>,
    /// Whether launchd started the running daemon (default true).
    launchd: Option<bool>,
    holder: Option<String>,
    accessibility: Option<String>,
    screen_recording: Option<String>,
    #[serde(default)]
    on_request: HashMap<String, String>,
    #[serde(default)]
    granted_on_prompt: Vec<String>,
    calls_log: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Daemon {
    Running,
    NotRunning,
    Unreachable,
}

#[derive(Debug)]
struct State {
    daemon: Daemon,
    current_build: bool,
    launchd: bool,
    accessibility: GrantState,
    screen_recording: GrantState,
    asked: HashSet<Grant>,
}

/// The scripted service. See the module comment.
pub struct ScriptedGrants {
    holder: String,
    on_request: HashMap<Grant, RequestOutcome>,
    granted_on_prompt: HashSet<Grant>,
    calls_log: Option<PathBuf>,
    state: Mutex<State>,
}

fn grant_named(name: &str) -> Result<Grant, String> {
    Grant::parse(name).ok_or_else(|| format!("`{name}` is not a grant"))
}

fn state_named(name: &str) -> Result<GrantState, String> {
    match name {
        "granted" => Ok(GrantState::Granted),
        "denied" => Ok(GrantState::Denied),
        "not-determined" => Ok(GrantState::NotDetermined),
        other => Err(format!("`{other}` is not a grant state")),
    }
}

impl ScriptedGrants {
    /// The service the script describes.
    ///
    /// # Errors
    /// The script cannot be read or does not parse, or names an unknown grant,
    /// state or outcome.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let script: Script = serde_json::from_str(&text)
            .map_err(|error| format!("{} does not parse: {error}", path.display()))?;

        let daemon = match script.daemon.as_deref().unwrap_or("running") {
            "running" => Daemon::Running,
            "not-running" => Daemon::NotRunning,
            "unreachable" => Daemon::Unreachable,
            other => return Err(format!("`{other}` is not a daemon state")),
        };
        let mut on_request = HashMap::new();
        for (grant, outcome) in &script.on_request {
            let outcome = RequestOutcome::parse(outcome)
                .ok_or_else(|| format!("`{outcome}` is not a request outcome"))?;
            on_request.insert(grant_named(grant)?, outcome);
        }
        let mut granted_on_prompt = HashSet::new();
        for grant in &script.granted_on_prompt {
            granted_on_prompt.insert(grant_named(grant)?);
        }
        Ok(Self {
            holder: script.holder.unwrap_or_else(|| "Agent Harbor".to_string()),
            on_request,
            granted_on_prompt,
            calls_log: script.calls_log,
            state: Mutex::new(State {
                daemon,
                current_build: script.build.as_deref().unwrap_or("same") == "same",
                launchd: script.launchd.unwrap_or(true),
                accessibility: state_named(script.accessibility.as_deref().unwrap_or("granted"))?,
                screen_recording: state_named(
                    script.screen_recording.as_deref().unwrap_or("granted"),
                )?,
                asked: HashSet::new(),
            }),
        })
    }

    /// Append one call to the calls log, if the script names one.
    fn record(&self, call: &str, grant: Option<Grant>) {
        let Some(path) = &self.calls_log else {
            return;
        };
        let line = match grant {
            Some(grant) => serde_json::json!({ "call": call, "grant": grant.as_str() }),
            None => serde_json::json!({ "call": call }),
        };
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write as _;
            let _ = writeln!(file, "{line}");
        }
    }

    fn with_state<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        change(&mut state)
    }
}

#[async_trait]
impl GrantService for ScriptedGrants {
    fn applicable(&self) -> bool {
        true
    }

    async fn read(&self) -> GrantRead {
        self.with_state(|state| match state.daemon {
            Daemon::NotRunning => GrantRead::NotRunning,
            Daemon::Unreachable => {
                GrantRead::Unreachable("the scripted daemon does not answer".to_string())
            }
            Daemon::Running => GrantRead::Snapshot(GrantSnapshot {
                accessibility: state.accessibility,
                screen_recording: state.screen_recording,
                holder: self.holder.clone(),
                automating: false,
                app_bundle_required: None,
            }),
        })
    }

    async fn daemon_build(&self) -> DaemonBuild {
        self.with_state(|state| match state.daemon {
            Daemon::NotRunning => DaemonBuild::Stopped,
            _ if state.current_build => DaemonBuild::Current,
            _ => DaemonBuild::Other("the scripted daemon is another build".to_string()),
        })
    }

    async fn start_daemon(&self) -> Result<(), String> {
        self.record("start", None);
        self.with_state(|state| {
            state.daemon = Daemon::Running;
            state.current_build = true;
            state.launchd = true;
        });
        Ok(())
    }

    async fn started_outside_launchd(&self) -> bool {
        self.with_state(|state| state.daemon == Daemon::Running && !state.launchd)
    }

    async fn hand_over_to_launchd(&self) -> Result<(), String> {
        self.record("hand-over", None);
        self.with_state(|state| state.launchd = true);
        Ok(())
    }

    async fn stop_daemon(&self) -> Result<(), String> {
        self.record("stop", None);
        self.with_state(|state| state.daemon = Daemon::NotRunning);
        Ok(())
    }

    async fn request(&self, grant: Grant) -> Result<RequestOutcome, String> {
        self.record("request", Some(grant));
        let scripted = self.on_request.get(&grant).copied();
        let outcome = self.with_state(|state| {
            let given = match grant {
                Grant::Accessibility => state.accessibility,
                Grant::ScreenRecording => state.screen_recording,
            };
            if given == GrantState::Granted {
                return RequestOutcome::AlreadyGranted;
            }
            if !state.asked.insert(grant) {
                return RequestOutcome::OsSuppressed;
            }
            RequestOutcome::PromptRaised
        });
        let outcome = scripted.unwrap_or(outcome);
        if outcome == RequestOutcome::PromptRaised && self.granted_on_prompt.contains(&grant) {
            self.with_state(|state| match grant {
                Grant::Accessibility => state.accessibility = GrantState::Granted,
                Grant::ScreenRecording => state.screen_recording = GrantState::Granted,
            });
        }
        Ok(outcome)
    }

    fn open_settings(&self, grant: Grant) -> Result<(), String> {
        self.record("open-settings", Some(grant));
        Ok(())
    }
}
