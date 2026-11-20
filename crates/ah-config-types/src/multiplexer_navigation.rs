// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[multiplexer.navigation]`: the user's commands that focus a session's pane
//! where the multiplexer backend cannot reach it
//! (`specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md` § External
//! focus commands).
//!
//! ```toml
//! [multiplexer.navigation]
//! focus-command = ["my-focus-script", "{host}", "{window_id}", "{pane}"]
//! locate-command = ["my-locate-script", "{session_id}"]
//! command-timeout = 5
//! ```
//!
//! Both commands run programs, so the keys are read from the host's own
//! layers only (system, user, environment): a repository or workspace layer
//! that sets them is refused ([`layer_faults`]). Agent Harbor ships no command:
//! the defaults are empty.
//!
//! The root key `multiplexer` is also the name `[general] multiplexer = "tmux"`
//! is hoisted to (the multiplexer choice), so a layer's `[multiplexer]` table
//! is moved to the root key [`LAYER_KEY`] when the layer is read
//! ([`normalize_layer`]): the choice and the navigation table never collide
//! when layers merge. The environment form follows `specs/Configuration.md`:
//! `AH_MULTIPLEXER_NAVIGATION_FOCUS_COMMAND='["my-focus-script","{host}"]'`,
//! `AH_MULTIPLEXER_NAVIGATION_LOCATE_COMMAND` (JSON arrays) and
//! `AH_MULTIPLEXER_NAVIGATION_COMMAND_TIMEOUT` (seconds), which the
//! environment layer holds as the flat keys [`ENV_KEYS`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The root key a layer's `[multiplexer.navigation]` table is read into.
pub const LAYER_KEY: &str = "multiplexer-navigation";

/// The flat keys of the environment form (`AH_` prefix, the dotted path's
/// dots and dashes as underscores): the focus command, the locate command,
/// the timeout.
pub const ENV_KEYS: [&str; 3] = [
    "multiplexer-navigation-focus-command",
    "multiplexer-navigation-locate-command",
    "multiplexer-navigation-command-timeout",
];

/// Seconds before either command is abandoned when `command-timeout` is not
/// set.
pub const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 5;

/// The longest `command-timeout` accepted, in seconds: Next waits for the
/// command.
pub const MAX_COMMAND_TIMEOUT_SECS: u64 = 60;

/// `[multiplexer.navigation]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct MultiplexerNavigation {
    /// Run to focus a session's pane that the backend cannot focus itself:
    /// an argv array, never passed to a shell. Each element may contain the
    /// placeholders `{session_id}`, `{session_name}`, `{host}`,
    /// `{multiplexer}`, `{mux_session}`, `{window}`, `{window_id}`, `{pane}`
    /// and `{local_host}`; an element whose placeholder has no value is
    /// dropped. Exit status 0 means the pane is in front.
    #[schemars(length(min = 1))]
    pub focus_command: Option<Vec<String>>,
    /// Run to find a session's pane when Agent Harbor has no complete record
    /// of it: prints one JSON object with any of `host`, `multiplexer`,
    /// `mux_session`, `window`, `window_id` and `pane`.
    #[schemars(length(min = 1))]
    pub locate_command: Option<Vec<String>>,
    /// Seconds before either command is abandoned (default 5).
    #[schemars(range(min = 1, max = 60))]
    pub command_timeout: Option<u64>,
}

impl MultiplexerNavigation {
    /// The timeout in seconds, the default when unset.
    pub fn timeout_secs(&self) -> u64 {
        self.command_timeout.unwrap_or(DEFAULT_COMMAND_TIMEOUT_SECS)
    }
}

/// Move a layer's `[multiplexer]` table to [`LAYER_KEY`] (see the module
/// documentation). A `multiplexer` string, the multiplexer choice, stays.
/// Run before `[general]` is hoisted, so a `[general] multiplexer` string is
/// hoisted beside the navigation table, not shadowed by it. Returns the
/// faults of the table's other keys, as `(dotted key, problem)` pairs: the
/// table holds only `navigation`.
pub fn normalize_layer(json: &mut serde_json::Value) -> Vec<(String, String)> {
    let Some(root) = json.as_object_mut() else {
        return Vec::new();
    };
    if !root.get("multiplexer").is_some_and(serde_json::Value::is_object) {
        return Vec::new();
    }
    let Some(serde_json::Value::Object(mut table)) = root.remove("multiplexer") else {
        return Vec::new();
    };
    if let Some(navigation) = table.remove("navigation") {
        root.insert(LAYER_KEY.to_string(), navigation);
    }
    table
        .keys()
        .map(|key| {
            (
                format!("multiplexer.{key}"),
                "unknown key; [multiplexer] holds only the navigation table".to_string(),
            )
        })
        .collect()
}

/// Whether a layer of this kind may set the keys: the host's own layers may,
/// a repository's or a workspace's may not (they could make the viewer run
/// a program).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerKind {
    Host,
    RepositoryOrWorkspace,
}

/// The faults of one configuration layer `json` (normalized by
/// [`normalize_layer`]) for these keys, as `(dotted key, problem)` pairs: the
/// table set by a layer that may not set it.
pub fn layer_faults(json: &serde_json::Value, kind: LayerKind) -> Vec<(String, String)> {
    let mut faults = Vec::new();
    if kind == LayerKind::RepositoryOrWorkspace {
        if let Some(table) = json.get(LAYER_KEY).and_then(|v| v.as_object()) {
            for key in table.keys() {
                faults.push((
                    format!("multiplexer.navigation.{key}"),
                    "refused: it runs a program, so only the host's own layers (system, user, \
                     environment) may set it"
                        .to_string(),
                ));
            }
        }
    }
    faults
}

/// The keys as the host's merged layers set them (`json`: the merged
/// document of the system, user and environment layers): the table, then
/// the environment's flat keys, which win. A value of the wrong shape is an
/// error naming its key.
pub fn from_host_json(json: &serde_json::Value) -> Result<MultiplexerNavigation, String> {
    let mut navigation = match json.get(LAYER_KEY) {
        None | Some(serde_json::Value::Null) => MultiplexerNavigation::default(),
        Some(value) => serde_json::from_value::<MultiplexerNavigation>(value.clone())
            .map_err(|error| format!("multiplexer.navigation: {error}"))?,
    };
    let [focus, locate, timeout] = ENV_KEYS;
    if let Some(value) = json.get(focus) {
        navigation.focus_command = Some(env_argv(focus, value)?);
    }
    if let Some(value) = json.get(locate) {
        navigation.locate_command = Some(env_argv(locate, value)?);
    }
    if let Some(value) = json.get(timeout) {
        let secs = match value {
            serde_json::Value::Number(number) => number.as_u64(),
            serde_json::Value::String(text) => text.trim().parse::<u64>().ok(),
            _ => None,
        };
        navigation.command_timeout = Some(
            secs.filter(|secs| (1..=MAX_COMMAND_TIMEOUT_SECS).contains(secs))
                .ok_or_else(|| {
                    format!(
                        "{}: not a whole number of seconds from 1 to {MAX_COMMAND_TIMEOUT_SECS}",
                        env_name(timeout)
                    )
                })?,
        );
    }
    if let Some(timeout) = navigation.command_timeout {
        if !(1..=MAX_COMMAND_TIMEOUT_SECS).contains(&timeout) {
            return Err(format!(
                "multiplexer.navigation.command-timeout: {timeout} is not from 1 to \
                 {MAX_COMMAND_TIMEOUT_SECS} seconds"
            ));
        }
    }
    for (key, argv) in [
        ("focus-command", &navigation.focus_command),
        ("locate-command", &navigation.locate_command),
    ] {
        if argv.as_ref().is_some_and(Vec::is_empty) {
            return Err(format!("multiplexer.navigation.{key}: an empty command"));
        }
    }
    Ok(navigation)
}

/// The environment variable of the flat key `key`.
fn env_name(key: &str) -> String {
    format!("AH_{}", key.replace('-', "_").to_ascii_uppercase())
}

/// An argv array given in the environment as JSON (`["a","b"]`).
fn env_argv(key: &str, value: &serde_json::Value) -> Result<Vec<String>, String> {
    let parsed = match value {
        serde_json::Value::String(text) => serde_json::from_str::<Vec<String>>(text).ok(),
        serde_json::Value::Array(_) => serde_json::from_value::<Vec<String>>(value.clone()).ok(),
        _ => None,
    };
    parsed.ok_or_else(|| format!("{}: not a JSON array of strings", env_name(key)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_layer_table_moves_beside_the_multiplexer_choice() {
        let mut layer = json!({
            "multiplexer": { "navigation": { "focus-command": ["f", "{pane}"] } },
            "general": { "multiplexer": "tmux" },
        });
        assert!(normalize_layer(&mut layer).is_empty());
        assert_eq!(
            layer,
            json!({
                LAYER_KEY: { "focus-command": ["f", "{pane}"] },
                "general": { "multiplexer": "tmux" },
            })
        );
        // The choice as a string is left alone.
        let mut choice = json!({ "multiplexer": "zellij" });
        normalize_layer(&mut choice);
        assert_eq!(choice, json!({ "multiplexer": "zellij" }));
    }

    #[test]
    fn a_repository_layer_is_refused_and_a_host_layer_is_not() {
        let mut layer = json!({
            "multiplexer": { "navigation": { "focus-command": ["f"], "command-timeout": 3 } },
        });
        normalize_layer(&mut layer);
        assert!(layer_faults(&layer, LayerKind::Host).is_empty());
        let faults = layer_faults(&layer, LayerKind::RepositoryOrWorkspace);
        let keys: Vec<&str> = faults.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "multiplexer.navigation.command-timeout",
                "multiplexer.navigation.focus-command"
            ]
        );
        let mut stray = json!({ "multiplexer": { "nope": 1 } });
        assert_eq!(normalize_layer(&mut stray)[0].0, "multiplexer.nope");
    }

    #[test]
    fn the_environment_form_wins_and_is_checked() {
        let host = json!({
            LAYER_KEY: { "focus-command": ["file"], "command-timeout": 9 },
            "multiplexer-navigation-focus-command": "[\"env\", \"{host}\"]",
            "multiplexer-navigation-command-timeout": "2",
        });
        let navigation = from_host_json(&host).expect("valid");
        assert_eq!(
            navigation.focus_command,
            Some(vec!["env".to_string(), "{host}".to_string()])
        );
        assert_eq!(navigation.timeout_secs(), 2);
        assert_eq!(navigation.locate_command, None);
        let bad = json!({ "multiplexer-navigation-locate-command": "not json" });
        assert_eq!(
            from_host_json(&bad).unwrap_err(),
            "AH_MULTIPLEXER_NAVIGATION_LOCATE_COMMAND: not a JSON array of strings"
        );
        let zero = json!({ "multiplexer-navigation-command-timeout": "0" });
        assert!(from_host_json(&zero).is_err());
        assert_eq!(
            from_host_json(&json!({})).expect("empty").timeout_secs(),
            DEFAULT_COMMAND_TIMEOUT_SECS
        );
    }
}
