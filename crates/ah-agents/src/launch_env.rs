// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **launch-environment allowlist**: the only environment variables that
//! configuration may put into a launched agent's environment, or into the
//! environment of a process the agent starts
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Launch-environment
//! allowlist).
//!
//! Until this policy, configured variables were checked against a short
//! denylist of the names a launcher sets itself
//! (`ah_config_types::agent_config::launcher_env`). A denylist has to name
//! every dangerous variable, and it did not: `LD_PRELOAD`, `DYLD_*`,
//! `NODE_OPTIONS`, `BASH_ENV`, `GIT_SSH_COMMAND`, `GIT_CONFIG_*`,
//! `SSL_CERT_FILE` and `CLAUDE_CODE_USE_BEDROCK` all passed, and each one runs
//! code in the agent (or in every program it starts), moves its TLS trust, or
//! takes it off the LLM proxy route the launcher chose. An allowlist fails
//! closed: a name is accepted only when [`LAUNCH_ENV_ALLOWLIST`] lists it.
//!
//! [`launch_env_refusal`] is the one check, and every path that carries a
//! configured variable into an agent's environment applies it:
//!
//! - `agent-config.env` (`agent_config::session_settings`, `plan_env`);
//! - the native pass-through (`agent_config::native`): a leaf in an
//!   environment table of the agent's settings ([`assigned_env_variables`]:
//!   Claude Code's `env`, Codex's `shell_environment_policy.set`, an MCP
//!   server's `env`/`environment`);
//! - the agent-config settings document and `-c` overrides the Claude Code
//!   and Codex launchers merge into their own ([`strip_refused_env`],
//!   [`refused_override_env`]);
//! - a repository's own Claude Code settings files, which Claude Code loads
//!   by itself (`claude::repository_settings_problems`): the launch is
//!   refused rather than started with them;
//! - an MCP server's `env` from an Extension (`extensions_translate`) or from
//!   an operator's `--mcp-config` file
//!   (`mcp_config::load_operator_mcp_config_file`).
//!
//! The variables Agent Harbor's launchers set themselves (the LLM proxy
//! endpoint and credential, the agent's home, the network proxy and the CA
//! bundles of a connector server, the `AH_` launch state) never pass through
//! this check: they are the launch, not configuration.
//!
//! The check runs in three steps, so a name keeps the refusal it had before
//! the allowlist existed: a malformed name is refused in validation's words
//! (`validate_env_name`), a launcher-owned name naming its launcher
//! (`validate_not_launcher_owned`), and any other name the allowlist does not
//! list as not on the allowlist. Names are compared exactly: a differently
//! cased spelling of an allowlisted name is refused (on Windows it is the same
//! variable, so the refusal only asks for the listed spelling).

use ah_config_types::agent_config::{launcher_env, validate};
use serde_json::Value;

/// The environment variables configuration may set for a launched agent.
///
/// A name is here only when the programs that read it treat its value as
/// formatting, locale or a limit: it loads no code, names no program, file,
/// directory, endpoint, credential or provider, and changes no shell or
/// sandbox behaviour. Anything else, including every `LD_`/`DYLD_` loader
/// variable, every interpreter option (`NODE_OPTIONS`, `PYTHONPATH`,
/// `BASH_ENV`, …), every `GIT_` variable, every TLS trust variable
/// (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, …), `PATH`, `SHELL`, the editors
/// and pagers, and every provider or endpoint switch
/// (`CLAUDE_CODE_USE_BEDROCK`, `ANTHROPIC_BEDROCK_BASE_URL`, …), is refused.
/// Adding a name is a security decision: it needs the same argument for the
/// new name, recorded beside it.
pub const LAUNCH_ENV_ALLOWLIST: &[&str] = &[
    // Diagnostics and output formatting: read only to decide what to log and
    // how to colour it.
    "RUST_LOG",
    "RUST_BACKTRACE",
    "RUST_LIB_BACKTRACE",
    "NO_COLOR",
    "FORCE_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "CARGO_TERM_COLOR",
    "PYTHONUNBUFFERED",
    "PYTHONDONTWRITEBYTECODE",
    "CI",
    // Locale and time zone: data the C library and the runtimes read, never
    // code (`LOCPATH`, `GCONV_PATH` and `NLSPATH`, which choose files, are not
    // here).
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "TZ",
    // The agents' own documented limits, timeouts and opt-outs
    // (<https://code.claude.com/docs/en/settings#environment-variables>):
    // each is a number or a switch that turns optional traffic or output off.
    "MAX_THINKING_TOKENS",
    "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
    "BASH_DEFAULT_TIMEOUT_MS",
    "BASH_MAX_TIMEOUT_MS",
    "BASH_MAX_OUTPUT_LENGTH",
    "MCP_TIMEOUT",
    "MCP_TOOL_TIMEOUT",
    "MAX_MCP_OUTPUT_TOKENS",
    "DISABLE_TELEMETRY",
    "DISABLE_ERROR_REPORTING",
    "DISABLE_AUTOUPDATER",
    "DISABLE_BUG_COMMAND",
    "DISABLE_COST_WARNINGS",
    "DISABLE_NON_ESSENTIAL_MODEL_CALLS",
    "DISABLE_PROMPT_CACHING",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    "CLAUDE_CODE_DISABLE_TERMINAL_TITLE",
    "CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR",
];

/// Whether [`LAUNCH_ENV_ALLOWLIST`] lists `name`, spelled exactly.
#[must_use]
pub fn is_allowlisted(name: &str) -> bool {
    LAUNCH_ENV_ALLOWLIST.contains(&name)
}

/// Why configuration may not set the variable `name` in an agent's
/// environment, or `None` when it may: a malformed name (validation's words),
/// a name a launcher sets itself (naming the launcher), or a name the
/// allowlist does not list.
#[must_use]
pub fn launch_env_refusal(name: &str) -> Option<String> {
    if let Err(problem) = validate::validate_env_name(name)
        .and_then(|()| launcher_env::validate_not_launcher_owned(name))
    {
        return Some(problem);
    }
    (!is_allowlisted(name)).then(|| {
        format!(
            "`{name}` is not on Agent Harbor's launch-environment allowlist \
             (`ah_agents::launch_env::LAUNCH_ENV_ALLOWLIST`; Session-Settings.md § \
             Launch-environment allowlist): a variable outside it can load code into the agent \
             or a program it runs, or move its network, TLS, credential or provider route, so \
             configuration cannot set it"
        )
    })
}

/// The first of `names`, in sorted order, that configuration may not set,
/// with the refusal: what an MCP server's `env` is checked with
/// ([`launch_env_refusal`]), so a server with several such variables is
/// always refused naming the same one.
#[must_use]
pub fn first_refused<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<(String, String)> {
    let mut names: Vec<&str> = names.into_iter().collect();
    names.sort_unstable();
    names
        .into_iter()
        .find_map(|name| launch_env_refusal(name).map(|reason| (name.to_string(), reason)))
}

/// The keys of a settings document whose value is a table of environment
/// variables: Claude Code's settings `env`, an MCP server's `env` (Claude
/// Code, Codex, Gemini CLI, Qwen Code, Amp, ZCode, MiniMax Code) or
/// `environment` (OpenCode), and a Goose extension's `envs`.
const ENV_TABLE_KEYS: &[&str] = &["env", "environment", "envs"];

/// Codex's table of variables set for every command it runs
/// (`shell_environment_policy.set`,
/// <https://github.com/openai/codex/blob/main/docs/config.md#shell_environment_policy>).
const SHELL_ENVIRONMENT_SET: [&str; 2] = ["shell_environment_policy", "set"];

/// The index of the first environment table `path` passes through, as the
/// index of the segment that names the variable.
fn variable_index<S: AsRef<str>>(path: &[S]) -> Option<usize> {
    (0..path.len()).find_map(|index| {
        let key = path[index].as_ref();
        let opens_table = ENV_TABLE_KEYS.contains(&key)
            || (index > 0
                && path[index - 1].as_ref() == SHELL_ENVIRONMENT_SET[0]
                && key == SHELL_ENVIRONMENT_SET[1]);
        (opens_table && index + 1 < path.len()).then_some(index + 1)
    })
}

/// Every environment variable a value written at `path` of an agent's
/// settings assigns: the variable `path` itself names when it runs through an
/// environment table (`env.LD_PRELOAD`, `mcp_servers.x.env.LD_PRELOAD`,
/// `shell_environment_policy.set.LD_PRELOAD`, or anything under such a name),
/// and every key of an environment table inside `value` (an inline table or
/// an array of tables written at or above one).
#[must_use]
pub fn assigned_env_variables<S: AsRef<str>>(path: &[S], value: &Value) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(index) = variable_index(path) {
        names.push(path[index].as_ref().to_string());
        return names;
    }
    // The value starts inside an environment table when `path` ends at one.
    let in_table = path.last().is_some_and(|last| {
        ENV_TABLE_KEYS.contains(&last.as_ref())
            || (path.len() >= 2
                && path[path.len() - 2].as_ref() == SHELL_ENVIRONMENT_SET[0]
                && last.as_ref() == SHELL_ENVIRONMENT_SET[1])
    });
    if in_table {
        if let Value::Object(table) = value {
            names.extend(table.keys().cloned());
            return names;
        }
    }
    let parent_is_policy =
        path.last().is_some_and(|last| last.as_ref() == SHELL_ENVIRONMENT_SET[0]);
    collect_value_variables(value, parent_is_policy, &mut names);
    names
}

/// The keys of every environment table nested in `value`.
fn collect_value_variables(value: &Value, in_shell_policy: bool, names: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                let opens_table = ENV_TABLE_KEYS.contains(&key.as_str())
                    || (in_shell_policy && key == SHELL_ENVIRONMENT_SET[1]);
                match inner {
                    Value::Object(table) if opens_table => names.extend(table.keys().cloned()),
                    _ => collect_value_variables(inner, key == SHELL_ENVIRONMENT_SET[0], names),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_value_variables(item, false, names);
            }
        }
        _ => {}
    }
}

/// The first variable a value written at `path` assigns that configuration
/// may not set, with the refusal: what the native pass-through and the
/// launchers report for such a value.
#[must_use]
pub fn refused_assignment<S: AsRef<str>>(path: &[S], value: &Value) -> Option<(String, String)> {
    assigned_env_variables(path, value)
        .into_iter()
        .find_map(|name| launch_env_refusal(&name).map(|reason| (name, reason)))
}

/// Remove from a settings `document` every variable of every environment
/// table that configuration may not set (Claude Code's `env`, an MCP server's
/// `env`, Codex's `shell_environment_policy.set`, at any depth). This is the
/// launchers' half of the policy for a document that reached them other than
/// through the planner, which refuses such values itself. Returns the dotted
/// paths removed.
pub fn strip_refused_env(document: &mut Value) -> Vec<String> {
    let mut removed = Vec::new();
    strip_value(document, &mut Vec::new(), &mut removed);
    removed
}

fn strip_value(value: &mut Value, path: &mut Vec<String>, removed: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                path.push(key.clone());
                let in_table = variable_index(&[path.as_slice(), &[String::new()]].concat())
                    == Some(path.len());
                if in_table {
                    if let Some(Value::Object(table)) = map.get_mut(&key) {
                        let refused: Vec<String> = table
                            .keys()
                            .filter(|name| launch_env_refusal(name).is_some())
                            .cloned()
                            .collect();
                        for name in refused {
                            table.remove(&name);
                            removed.push(format!("{}.{name}", path.join(".")));
                        }
                    }
                } else if let Some(inner) = map.get_mut(&key) {
                    strip_value(inner, path, removed);
                }
                path.pop();
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_value(item, &mut Vec::new(), removed);
            }
        }
        _ => {}
    }
}

/// The refusal of one `-c <path>=<value>` override (Codex and Muse's form),
/// when it assigns a variable configuration may not set. The value is read as
/// TOML, as Codex reads it; a value that is not TOML is a string and assigns
/// only what its path names. A quoted path segment is read unquoted, so a
/// quoted spelling of a table key cannot pass for another key.
#[must_use]
pub fn refused_override_env(override_text: &str) -> Option<(String, String)> {
    let (path, value) = override_text.split_once('=').unwrap_or((override_text, ""));
    let path: Vec<&str> = path
        .trim()
        .split('.')
        .map(|segment| segment.trim().trim_matches(|c| c == '"' || c == '\''))
        .collect();
    let value = toml::from_str::<toml::Table>(&format!("value = {value}"))
        .ok()
        .and_then(|mut table| table.remove("value"))
        .and_then(|value| serde_json::to_value(value).ok())
        .unwrap_or_else(|| Value::String(value.to_string()));
    refused_assignment(&path, &value)
}

/// Drop from launch arguments every `-c <path>=<value>` (or `--config`)
/// override that assigns a variable configuration may not set
/// ([`refused_override_env`]): the Codex launcher's half of the policy for an
/// override that reached it other than through the planner, which never
/// delivers one. Returns the arguments kept and the overrides dropped.
#[must_use]
pub fn strip_refused_overrides(args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut kept = Vec::with_capacity(args.len());
    let mut dropped = Vec::new();
    let mut index = 0;
    while index < args.len() {
        if matches!(args[index].as_str(), "-c" | "--config") {
            if let Some(text) = args.get(index + 1) {
                if refused_override_env(text).is_some() {
                    dropped.push(text.clone());
                    index += 2;
                    continue;
                }
            }
        }
        kept.push(args[index].clone());
        index += 1;
    }
    (kept, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The variables fleet-review-1 found the denylist let through, each in a
    /// form that matters: a loader, an interpreter option, a shell start-up
    /// file, git's command and configuration injection, TLS trust, and Claude
    /// Code's provider switches and their endpoints.
    const DANGEROUS: &[&str] = &[
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
        "NODE_OPTIONS",
        "BASH_ENV",
        "GIT_SSH_COMMAND",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "GIT_CONFIG_GLOBAL",
        "SSL_CERT_FILE",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "ANTHROPIC_BEDROCK_BASE_URL",
        "ANTHROPIC_VERTEX_BASE_URL",
        "PATH",
    ];

    #[test]
    fn dangerous_variables_are_refused_and_the_allowlist_passes() {
        for name in DANGEROUS {
            let reason = launch_env_refusal(name).unwrap_or_else(|| panic!("{name} passed"));
            assert!(reason.contains("allowlist"), "{name}: {reason}");
        }
        for name in LAUNCH_ENV_ALLOWLIST {
            assert_eq!(launch_env_refusal(name), None, "{name}");
        }
        // Exact spelling only.
        assert!(launch_env_refusal("rust_log").is_some());
    }

    #[test]
    fn the_first_refused_name_is_the_first_in_sorted_order() {
        assert_eq!(first_refused(["RUST_LOG", "NO_COLOR"]), None);
        let (name, reason) =
            first_refused(["RUST_LOG", "NODE_OPTIONS", "BASH_ENV"]).expect("refused");
        assert_eq!(name, "BASH_ENV");
        assert!(reason.contains("allowlist"), "{reason}");
    }

    #[test]
    fn earlier_refusals_keep_their_words() {
        // A launcher-owned name names its launcher, in any case.
        let owned = launch_env_refusal("anthropic_base_url").expect("refused");
        assert!(owned.contains("Claude Code launcher"), "{owned}");
        // A malformed name gets validation's words.
        let malformed = launch_env_refusal("HTTPS_PROXY\0").expect("refused");
        assert!(
            malformed.contains("not a valid environment variable name"),
            "{malformed}"
        );
    }

    #[test]
    fn the_allowlist_has_no_duplicates_and_no_launcher_owned_name() {
        let mut names = LAUNCH_ENV_ALLOWLIST.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            LAUNCH_ENV_ALLOWLIST.len(),
            "a name is listed twice"
        );
        for name in LAUNCH_ENV_ALLOWLIST {
            assert!(validate::validate_env_name(name).is_ok(), "{name}");
            assert_eq!(launcher_env::launcher_owning(name), None, "{name}");
        }
    }

    #[test]
    fn assignments_are_found_by_path_and_inside_values() {
        let names = |path: &[&str], value: Value| assigned_env_variables(path, &value);
        assert_eq!(names(&["env", "LD_PRELOAD"], json!("x")), ["LD_PRELOAD"]);
        assert_eq!(
            names(&["env", "HTTPS_PROXY", "url"], json!("x")),
            ["HTTPS_PROXY"]
        );
        assert_eq!(
            names(&["shell_environment_policy", "set", "BASH_ENV"], json!("x")),
            ["BASH_ENV"]
        );
        assert_eq!(
            names(&["mcp_servers", "x", "env", "NODE_OPTIONS"], json!("x")),
            ["NODE_OPTIONS"]
        );
        assert_eq!(
            names(&["amp.mcpServers", "x", "env", "A"], json!("x")),
            ["A"]
        );
        assert_eq!(names(&["mcp", "x", "environment", "B"], json!("x")), ["B"]);
        assert_eq!(
            names(&["shell_environment_policy", "set"], json!({"C": "1"})),
            ["C"]
        );
        assert_eq!(
            names(&["shell_environment_policy"], json!({"set": {"D": "1"}})),
            ["D"]
        );
        assert_eq!(
            names(&["mcp_servers"], json!({"x": {"env": {"E": "1"}}})),
            ["E"]
        );
        assert_eq!(
            names(&["servers"], json!([{"name": "x", "env": {"F": "1"}}])),
            ["F"]
        );
        // Not an assignment: the policy's other keys, a leaf named `env`
        // holding a string, an unrelated setting.
        assert!(names(&["shell_environment_policy", "inherit"], json!("all")).is_empty());
        assert!(names(&["env"], json!("x")).is_empty());
        assert!(names(&["language"], json!("French")).is_empty());
    }

    #[test]
    fn overrides_and_documents_lose_only_refused_variables() {
        assert!(
            refused_override_env("shell_environment_policy.set.LD_PRELOAD=\"/x.so\"").is_some()
        );
        assert!(
            refused_override_env("shell_environment_policy.set={LD_PRELOAD=\"/x.so\"}").is_some()
        );
        assert!(refused_override_env("mcp_servers.x.env={NODE_OPTIONS=\"-r x\"}").is_some());
        assert_eq!(
            refused_override_env("shell_environment_policy.set.RUST_LOG=\"debug\""),
            None
        );
        assert_eq!(
            refused_override_env("shell_environment_policy.inherit=\"all\""),
            None
        );
        assert_eq!(refused_override_env("model_verbosity=\"high\""), None);
        // A quoted segment names the same key.
        assert!(refused_override_env("shell_environment_policy.\"set\".BASH_ENV=\"/x\"").is_some());
        let args: Vec<String> = [
            "-c",
            "shell_environment_policy.set.LD_PRELOAD=\"/x.so\"",
            "--config",
            "mcp_servers.x.env.NODE_OPTIONS=\"-r x\"",
            "-c",
            "shell_environment_policy.set.RUST_LOG=\"debug\"",
            "--sandbox",
            "read-only",
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
        let (kept, dropped) = strip_refused_overrides(&args);
        assert_eq!(
            kept,
            [
                "-c",
                "shell_environment_policy.set.RUST_LOG=\"debug\"",
                "--sandbox",
                "read-only"
            ]
        );
        assert_eq!(
            dropped,
            [
                "shell_environment_policy.set.LD_PRELOAD=\"/x.so\"",
                "mcp_servers.x.env.NODE_OPTIONS=\"-r x\""
            ]
        );

        let mut document = json!({
            "env": {"LD_PRELOAD": "/x.so", "RUST_LOG": "debug"},
            "language": "French",
            "mcpServers": {"x": {"command": "c", "env": {"BASH_ENV": "/x", "NO_COLOR": "1"}}}
        });
        let mut removed = strip_refused_env(&mut document);
        removed.sort();
        assert_eq!(removed, ["env.LD_PRELOAD", "mcpServers.x.env.BASH_ENV"]);
        assert_eq!(
            document,
            json!({
                "env": {"RUST_LOG": "debug"},
                "language": "French",
                "mcpServers": {"x": {"command": "c", "env": {"NO_COLOR": "1"}}}
            })
        );
    }
}
