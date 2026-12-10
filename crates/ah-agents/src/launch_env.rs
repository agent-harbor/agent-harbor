// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **launch-environment allowlist**: the only environment variables that
//! configuration may put into a launched agent's environment, or into the
//! environment of a process the agent starts
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Launch-environment
//! allowlist). The same list is the start of the **base allowlist** of what
//! an agent inherits from the process that launches it
//! ([`inherited_env_allowed`], [`clear_inherited_env`]; § Inherited
//! environment).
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

// ---------------------------------------------------------------------------
// The inherited environment
// ---------------------------------------------------------------------------
//
// Everything above limits what CONFIGURATION may put into an agent's
// environment. What follows limits what the agent INHERITS from the process
// that launches it (`Session-Settings.md` § Inherited environment): that
// process is an operator's shell, or a daemon an `ah` command auto-started
// from one, and its environment holds whatever that shell exported for
// everything else — a forge token, cloud credentials, an SSH agent socket, a
// loader preload. An agent can read its own environment, so whatever it
// inherits, a prompt can ask it to send somewhere.
//
// An agent therefore starts from a cleared environment plus the base
// allowlist ([`inherited_env_allowed`]), and then what its launcher sets.
// The clearing is a removal of every other inherited name, not
// `env_clear`: Agent Harbor rebuilds a prepared command's environment from
// its recorded changes in several places (the request-capture wrapper and the
// Linux sandbox of `ah agent start` read `Command::get_envs`), and after an
// `env_clear` a command no longer records its removals — a launcher's removal
// of an operator credential the deployment's own replaces would be lost on
// exactly those paths (`ah_proc_contain::server_secrets::allow_list_std`
// keeps removals for the same reason).

/// The variables, beyond [`LAUNCH_ENV_ALLOWLIST`], that every agent inherits
/// from the process that launches it.
///
/// The list is the environment the Linux sandbox of `ah agent start` has
/// always started agents with (`SANDBOX_RUNTIME_PARENT_ENV_VARS` and
/// `sandbox_parent_env_is_allowed` in `ah-cli`'s `agent::start`), which is
/// the evidence that the launchers need nothing else, plus what a launch
/// outside that sandbox needs and the sandbox supplies by itself: the
/// temporary directory, the network proxy, and the system variables of
/// Windows. The prefix rules and the `AH_` rule are [`INHERITED_ENV_PREFIXES`]
/// and [`inherited_env_allowed`].
pub const INHERITED_ENV_ALLOWLIST: &[&str] = &[
    // Program lookup, the user, the login shell and the terminal.
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "TERMINFO",
    "TERMINFO_DIRS",
    // The temporary directory (the sandbox points these at its own /tmp).
    "TMPDIR",
    "TMP",
    "TEMP",
    // The files the C library reads the locale and the zone from (the locale
    // and the zone themselves are in `LAUNCH_ENV_ALLOWLIST`).
    "LOCALE_ARCHIVE",
    "LOCALE_ARCHIVE_2_27",
    "TZDIR",
    // The XDG base directories and the display.
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_DIRS",
    "XDG_RUNTIME_DIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    // The system's TLS trust, as Nix and the distributions spell it.
    "NIX_SSL_CERT_FILE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SYSTEM_CERTIFICATE_PATH",
    // Nix profiles and the runtime data paths of the installed tools. NixOS
    // shells re-source the system environment (replacing the inherited PATH)
    // when `__NIXOS_SET_ENVIRONMENT_DONE` is missing.
    "NIX_PROFILES",
    "__NIXOS_SET_ENVIRONMENT_DONE",
    "LD_LIBRARY_PATH",
    "LIBEXEC_PATH",
    "FONTCONFIG_FILE",
    "FONTCONFIG_PATH",
    "GIO_EXTRA_MODULES",
    "GI_TYPELIB_PATH",
    "GTK_PATH",
    "GSETTINGS_SCHEMAS_PATH",
    "GDK_PIXBUF_MODULE_FILE",
    "QT_PLUGIN_PATH",
    "QML2_IMPORT_PATH",
    "XCURSOR_PATH",
    // The developer tool caches `ah agent start` exports for its agents
    // (`specs/Credentials-Management.md` § "Developer Caches In An AH-Managed
    // Home"), and the warm build-output directory of a branch build
    // (`specs/FS-Snapshots/FS-Snapshots-Overview.md`, FSS-AREQ-WARM5).
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "CARGO_TARGET_DIR",
    // The session's own capability token, which the in-session readers of
    // the notification queue present to the daemon
    // (`ah_notification_routing::session_reader`). It names only this
    // session, and the sandbox passes it explicitly for the same reason
    // (SDS5, `sandbox_daemon_session_access` in `ah-cli`); every other
    // secret-looking `AH_` name stays out ([`inherited_env_allowed`]).
    "AH_SESSION_TOKEN",
    // The Bearer JWT the executor puts in a Manager session's environment,
    // with `AH_API_BASE_URL`, so the `ah` commands the Manager runs reach the
    // server (`specs/Manager-Agent.md` § "How the credential reaches the
    // session", FM23 step 2, B38). The Manager runs unsandboxed and has it
    // only by inheritance; `ah_proc_contain` counts it as a server secret, so
    // the `AH_` rule alone would remove it.
    "AH_JWT",
    // The network proxy an operator's machine reaches the internet through.
    // A launch that routes the agent itself sets these, and its setting wins.
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    // Windows: the system and profile directories programs resolve
    // themselves, their DLLs and their settings from (compared without case,
    // as Windows does).
    "SYSTEMROOT",
    "WINDIR",
    "SYSTEMDRIVE",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "ALLUSERSPROFILE",
    "PUBLIC",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "PSMODULEPATH",
];

/// Name prefixes every agent inherits: every locale category, and the
/// variables of Agent Harbor's own injection libraries (the command-trace
/// shim's `AH_CMDTRACE_*` is covered by the `AH_` rule of
/// [`inherited_env_allowed`]). `AGENTHARBORFS_` covers the interpose shim's
/// switches (`AGENTHARBORFS_INTERPOSE_*`) and the branch a bound process
/// belongs to (`AGENTHARBORFS_BRANCH_ID`, `ah-cli`'s `branch_context`):
/// without the branch id the shim, which the preload keeps, would run
/// unbound instead of failing closed, and write to the host tree.
pub const INHERITED_ENV_PREFIXES: &[&str] = &["LC_", "AH_H5_FS_INTERPOSE_", "AGENTHARBORFS_"];

/// The variables a graphical agent (Cursor's and Antigravity's editors)
/// inherits besides the base allowlist: what an Electron application needs
/// to open its window on the operator's desktop and reach its keyring.
pub const DESKTOP_SESSION_ENV: &[&str] = &[
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
    "DESKTOP_SESSION",
];

/// The loader variables that make every program load a library: kept only
/// as far as they name Agent Harbor's own injection libraries
/// ([`is_agent_harbor_injection`]).
pub const PRELOAD_ENV: &[&str] = &["LD_PRELOAD", "DYLD_INSERT_LIBRARIES"];

/// The file stems of Agent Harbor's own injection libraries: the
/// command-trace shim (`crates/ah-command-trace-shim`, which `ah`'s recorder
/// preloads and every child must keep loading for its commands to be
/// traced), the AgentHarborFS interpose shim
/// (`crates/agentharborfs-interpose-shim`, which redirects a branch's file
/// writes) and the sandbox interpose shim (`crates/ah-sandbox-interpose-shim`).
const AGENT_HARBOR_INJECTION_STEMS: &[&str] = &[
    ah_command_trace_proto::shim_artifact::SHIM_LIB_NAME,
    "agentharborfs_interpose_shim",
    "ah_sandbox_interpose_shim",
];

/// Whether one entry of a preload list is one of Agent Harbor's own
/// injection libraries, in any platform's spelling (`lib<stem>.so`,
/// `lib<stem>.dylib`, `<stem>.dll`) or as Cargo's hash-suffixed copy under
/// `deps/` (`lib<stem>-<hash>.so`).
#[must_use]
pub fn is_agent_harbor_injection(entry: &str) -> bool {
    let file = entry.rsplit(['/', '\\']).next().unwrap_or(entry);
    if ah_command_trace_proto::shim_artifact::is_shim_file_name(file) {
        return true;
    }
    let Some((base, extension)) = file.rsplit_once('.') else {
        return false;
    };
    if !matches!(extension, "so" | "dylib" | "dll") {
        return false;
    }
    let base = base.strip_prefix("lib").unwrap_or(base);
    let stem = base.split_once('-').map_or(base, |(stem, _hash)| stem);
    AGENT_HARBOR_INJECTION_STEMS.contains(&stem)
}

/// Compare two variable names as the platform does: exactly on Unix, without
/// ASCII case on Windows.
fn same_env_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn listed(list: &[&str], name: &str) -> bool {
    list.iter().any(|listed| same_env_name(listed, name))
}

/// The launcher-owned variables (`launcher_env::LAUNCHER_OWNED_ENV`) that
/// belong to `agent`'s own launcher: its endpoint, home and provider
/// switches, which an operator may export for that agent and which reach it
/// when its launcher does not set them itself. Each launcher is named by one
/// variable it owns (two for a launcher that shares the OpenAI-compatible
/// provider variables).
#[must_use]
pub fn agent_owned_env(agent: &str) -> Vec<&'static str> {
    let anchors: &[&str] = match agent {
        "claude" => &["CLAUDE_CONFIG_DIR"],
        "codex" => &["CODEX_HOME", "OPENAI_BASE_URL"],
        "gemini" => &["GEMINI_DIR"],
        "copilot" => &["COPILOT_HOME"],
        "cursor" | "cursor-cli" | "cursor-gui" => &["CURSOR_API_ENDPOINT"],
        "opencode" => &["OPENCODE_CONFIG", "OPENAI_BASE_URL"],
        "amp" => &["AMP_URL"],
        "grok" => &["GROK_HOME"],
        "muse" => &["META_API_KEY"],
        "minimax-code" | "mcode" => &["MINIMAX_DATA_DIR"],
        "qwen" => &["QWEN_DEFAULT_AUTH_TYPE", "OPENAI_BASE_URL"],
        "goose" => &["GOOSE_PROVIDER", "OPENAI_BASE_URL"],
        "zcode" => &["ZCODE_DATA_BASE_DIR"],
        _ => &[],
    };
    let launchers: Vec<launcher_env::LauncherName> = anchors
        .iter()
        .filter_map(|anchor| launcher_env::launcher_owning(anchor))
        .collect();
    launcher_env::LAUNCHER_OWNED_ENV
        .iter()
        .filter(|(_, launcher)| launchers.contains(launcher))
        .map(|(name, _)| *name)
        .collect()
}

/// Every variable `agent` inherits by name besides the base allowlist: its
/// own credentials, in every spelling its CLI reads
/// (`llm_credentials::preserved_credential_env_vars`), its launcher's own
/// variables ([`agent_owned_env`]), and, for a graphical agent, the desktop
/// session ([`DESKTOP_SESSION_ENV`]).
#[must_use]
pub fn agent_inherited_env(agent: &str) -> Vec<&'static str> {
    let mut names = crate::llm_credentials::preserved_credential_env_vars(agent);
    names.extend(agent_owned_env(agent));
    if matches!(agent, "cursor-gui" | "antigravity-gui") {
        names.extend(DESKTOP_SESSION_ENV);
    }
    names.sort_unstable();
    names.dedup();
    names
}

/// Whether an agent whose own variables are `own` ([`agent_inherited_env`])
/// inherits the variable `name` from the process that launches it: a name of
/// [`LAUNCH_ENV_ALLOWLIST`] (one list: what configuration may set, an agent
/// may also inherit), of [`INHERITED_ENV_ALLOWLIST`] or of `own`, a name with
/// a prefix of [`INHERITED_ENV_PREFIXES`], or an `AH_` name that is neither a
/// server's secret nor looks like one
/// (`ah_proc_contain::server_secrets::child_env_allowed`: the launch state
/// Agent Harbor's own tools inside the session read).
///
/// The loader preload variables ([`PRELOAD_ENV`]) are not decided here: they
/// are inherited only as far as they name Agent Harbor's own libraries
/// ([`inherited_env_changes`]).
#[must_use]
pub fn inherited_env_allowed(name: &str, own: &[&str]) -> bool {
    let upper;
    let prefixed = if cfg!(windows) {
        upper = name.to_ascii_uppercase();
        upper.as_str()
    } else {
        name
    };
    listed(LAUNCH_ENV_ALLOWLIST, name)
        || listed(INHERITED_ENV_ALLOWLIST, name)
        || listed(own, name)
        || INHERITED_ENV_PREFIXES.iter().any(|prefix| prefixed.starts_with(prefix))
        || (prefixed.starts_with("AH_")
            && ah_proc_contain::server_secrets::child_env_allowed(std::ffi::OsStr::new(prefixed)))
}

/// One change [`clear_inherited_env`] makes to a command's environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InheritedEnvChange {
    /// The agent must not inherit the variable.
    Remove(std::ffi::OsString),
    /// The agent inherits the variable with this value instead (a preload
    /// list reduced to Agent Harbor's own libraries).
    Set(std::ffi::OsString, std::ffi::OsString),
}

/// The changes that give `agent` only the part of `parent` it may inherit:
/// a removal for every variable [`inherited_env_allowed`] refuses (and every
/// name that is not Unicode, which no rule can read), and a preload list
/// ([`PRELOAD_ENV`]) cut down to Agent Harbor's own libraries, or removed
/// when it names none. A name `decided` reports — one the command already
/// sets or removes — is the launcher's own decision and is left alone, as is
/// a Windows per-drive directory (`=C:`), which only the shell reads.
pub fn inherited_env_changes(
    agent: &str,
    decided: impl Fn(&str) -> bool,
    parent: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<InheritedEnvChange> {
    let own = agent_inherited_env(agent);
    let mut changes = Vec::new();
    for (name, value) in parent {
        let Some(text) = name.to_str() else {
            changes.push(InheritedEnvChange::Remove(name));
            continue;
        };
        if text.starts_with('=') || decided(text) {
            continue;
        }
        if listed(PRELOAD_ENV, text) {
            if let Some(change) = reduced_preload(&name, &value) {
                changes.push(change);
            }
            continue;
        }
        if !inherited_env_allowed(text, &own) {
            changes.push(InheritedEnvChange::Remove(name));
        }
    }
    changes
}

/// A preload list cut down to Agent Harbor's own libraries: `None` when every
/// entry is one (nothing to change), a removal when none is, otherwise the
/// kept entries, joined with colons, which both loaders read. Each list is
/// split as its loader splits it: `LD_PRELOAD` at colons and white space
/// (<https://man7.org/linux/man-pages/man8/ld.so.8.html>),
/// `DYLD_INSERT_LIBRARIES` at colons only (dyld(1)), so a macOS path with a
/// space in it (`/Applications/Agent Harbor.app/…`) stays one entry.
fn reduced_preload(name: &std::ffi::OsStr, value: &std::ffi::OsStr) -> Option<InheritedEnvChange> {
    let Some(text) = value.to_str() else {
        return Some(InheritedEnvChange::Remove(name.to_os_string()));
    };
    let splits_at_white_space = name != "DYLD_INSERT_LIBRARIES";
    let entries: Vec<&str> = text
        .split(|c: char| c == ':' || (splits_at_white_space && c.is_whitespace()))
        .filter(|e| !e.is_empty())
        .collect();
    let kept: Vec<&str> = entries
        .iter()
        .copied()
        .filter(|entry| is_agent_harbor_injection(entry))
        .collect();
    if kept.len() == entries.len() {
        None
    } else if kept.is_empty() {
        Some(InheritedEnvChange::Remove(name.to_os_string()))
    } else {
        Some(InheritedEnvChange::Set(
            name.to_os_string(),
            kept.join(":").into(),
        ))
    }
}

/// Start `agent` from a cleared environment: remove from `command` every
/// variable of this process's environment that `agent` may not inherit, and
/// cut a preload list down to Agent Harbor's own libraries
/// ([`inherited_env_changes`]). Every launcher's `prepare_launch` calls it
/// last, on the command it returns, so what the launcher set or removed
/// stands and nothing else the launching process has reaches the agent.
///
/// `agent` is the agent's credential name (`claude`, `codex`, `copilot`, …,
/// as `llm_credentials::launch_credential_roles` knows it): it decides which
/// credentials and launcher variables the agent keeps.
pub fn clear_inherited_env(command: &mut tokio::process::Command, agent: &str) {
    let decided: Vec<String> = command
        .as_std()
        .get_envs()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    let changes = inherited_env_changes(
        agent,
        |name| decided.iter().any(|set| same_env_name(set, name)),
        std::env::vars_os(),
    );
    for change in changes {
        match change {
            InheritedEnvChange::Remove(name) => {
                command.env_remove(name);
            }
            InheritedEnvChange::Set(name, value) => {
                command.env(name, value);
            }
        }
    }
}

/// The `include_only` patterns of the `shell_environment_policy` the Codex
/// launcher gives Codex
/// (<https://github.com/openai/codex/blob/main/docs/config.md#shell_environment_policy>):
/// the base allowlist ([`LAUNCH_ENV_ALLOWLIST`], [`INHERITED_ENV_ALLOWLIST`],
/// [`INHERITED_ENV_PREFIXES`] as `*` patterns, the `AH_` launch state) and
/// the preload variables, which the launch has already cut down to Agent
/// Harbor's own libraries. Codex's own credentials and launcher variables are
/// not in it, and [`codex_tool_env_policy_args`] excludes the ones the `AH_*`
/// pattern would let through: a command the model runs gets the base
/// environment, never the key Codex talks to its provider with.
#[must_use]
pub fn codex_tool_env_include_only() -> Vec<String> {
    LAUNCH_ENV_ALLOWLIST
        .iter()
        .chain(INHERITED_ENV_ALLOWLIST)
        .chain(PRELOAD_ENV)
        .map(|name| (*name).to_string())
        .chain(INHERITED_ENV_PREFIXES.iter().map(|prefix| format!("{prefix}*")))
        .chain(std::iter::once("AH_*".to_string()))
        .collect()
}

/// The `-c` overrides that set Codex's `shell_environment_policy` to the base
/// allowlist ([`codex_tool_env_include_only`]) minus `private`, the names the
/// Codex launcher passes Codex a credential in that the `AH_*` pattern would
/// otherwise keep (the bearer token of its HTTP-only ChatGPT provider).
/// Codex applies `exclude` before `include_only`, whatever their order on the
/// command line. `inherit` is left at Codex's
/// default (`all`) on purpose: Codex puts its own `apply_patch` alias
/// directory on its `PATH` when it starts (`codex-rs/arg0`), and only an
/// inherited `PATH` carries it to the commands it runs; `include_only` then
/// keeps nothing outside the allowlist. Codex's default excludes (`*KEY*`,
/// `*SECRET*`, `*TOKEN*`) stay off, as Codex ships them: they would also take
/// the session's own `AH_SESSION_TOKEN`, which the base allowlist keeps for
/// the `ah` commands run inside the session, and `include_only` already
/// leaves out Codex's credentials. A configured `tool-environment` setting
/// comes later on the command line and still applies.
#[must_use]
pub fn codex_tool_env_policy_args(private: &[&str]) -> [String; 4] {
    let include_only = codex_tool_env_include_only();
    [
        "-c".to_string(),
        format!(
            "shell_environment_policy.include_only=[{}]",
            toml_string_list(include_only.iter().map(String::as_str))
        ),
        "-c".to_string(),
        format!(
            "shell_environment_policy.exclude=[{}]",
            toml_string_list(private.iter().copied())
        ),
    ]
}

/// `items` as the inside of a TOML array of basic strings. Rust's `Debug`
/// quoting of these names (ASCII letters, digits, `_`, `*`, `(`, `)`) is
/// TOML's (<https://toml.io/en/v1.0.0#string>).
fn toml_string_list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items.map(|item| format!("{item:?}")).collect::<Vec<_>>().join(",")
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

    fn parent(pairs: &[(&str, &str)]) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        pairs.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect()
    }

    fn removed(changes: &[InheritedEnvChange]) -> Vec<String> {
        let mut names: Vec<String> = changes
            .iter()
            .filter_map(|change| match change {
                InheritedEnvChange::Remove(name) => Some(name.to_string_lossy().into_owned()),
                InheritedEnvChange::Set(..) => None,
            })
            .collect();
        names.sort();
        names
    }

    /// The operator's unrelated secrets, SSH agent and foreign preload are
    /// removed; the base allowlist, the agent's own credential and launcher
    /// variables, and the non-secret `AH_` launch state stay.
    #[test]
    fn an_agent_keeps_only_the_base_allowlist_and_its_own_variables() {
        let environment = parent(&[
            ("GH_TOKEN", "t"),
            ("AWS_SECRET_ACCESS_KEY", "s"),
            ("AWS_ACCESS_KEY_ID", "i"),
            ("SSH_AUTH_SOCK", "/tmp/ssh"),
            ("LD_PRELOAD", "/opt/libforeign.so"),
            ("NODE_OPTIONS", "--require /x.js"),
            ("OPENAI_API_KEY", "other agent's key"),
            ("AH_SAFETY_DESCRIPTOR_KEY", "fleet secret"),
            ("PATH", "/bin"),
            ("HOME", "/home/a"),
            ("TERM", "xterm"),
            ("LANG", "C.UTF-8"),
            ("LC_ADDRESS", "C"),
            ("RUST_LOG", "debug"),
            ("HTTPS_PROXY", "http://proxy:3128"),
            ("CARGO_TARGET_DIR", "/cache/target"),
            ("ANTHROPIC_API_KEY", "own key"),
            ("ANTHROPIC_BASE_URL", "https://gateway"),
            ("CLAUDE_CONFIG_DIR", "/home/a/.claude-work"),
            ("AH_CMDTRACE_SOCKET", "/run/ah/trace.sock"),
            ("AH_SESSION_ID", "s-1"),
            ("AGENTHARBORFS_INTERPOSE_ROOT", "/branch"),
            // A Manager session's server credential and endpoint, and the
            // AgentHarborFS branch a bound process belongs to.
            ("AH_JWT", "the Manager's JWT"),
            ("AH_API_BASE_URL", "https://ah.example"),
            ("AGENTHARBORFS_BRANCH_ID", "branch-1"),
        ]);
        let changes = inherited_env_changes("claude", |_| false, environment);
        assert_eq!(
            removed(&changes),
            [
                "AH_SAFETY_DESCRIPTOR_KEY",
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "GH_TOKEN",
                "LD_PRELOAD",
                "NODE_OPTIONS",
                "OPENAI_API_KEY",
                "SSH_AUTH_SOCK",
            ]
        );
        assert!(changes.iter().all(|change| matches!(change, InheritedEnvChange::Remove(_))));
    }

    /// One agent's credential is another's unrelated secret: Copilot keeps
    /// the GitHub token Claude Code loses, Codex keeps its OpenAI key and
    /// endpoint, and a graphical agent keeps the desktop session.
    #[test]
    fn credentials_and_launcher_variables_follow_the_agent() {
        let environment = || {
            parent(&[
                ("GH_TOKEN", "t"),
                ("OPENAI_API_KEY", "k"),
                ("OPENAI_BASE_URL", "https://gateway"),
                ("CODEX_HOME", "/home/a/.codex-work"),
                ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1/bus"),
            ])
        };
        assert_eq!(
            removed(&inherited_env_changes("copilot", |_| false, environment())),
            [
                "CODEX_HOME",
                "DBUS_SESSION_BUS_ADDRESS",
                "OPENAI_API_KEY",
                "OPENAI_BASE_URL"
            ]
        );
        assert_eq!(
            removed(&inherited_env_changes("codex", |_| false, environment())),
            ["DBUS_SESSION_BUS_ADDRESS", "GH_TOKEN"]
        );
        assert_eq!(
            removed(&inherited_env_changes(
                "cursor-gui",
                |_| false,
                environment()
            )),
            [
                "CODEX_HOME",
                "GH_TOKEN",
                "OPENAI_API_KEY",
                "OPENAI_BASE_URL"
            ]
        );
        // An agent Agent Harbor knows no credentials for keeps none.
        assert_eq!(
            removed(&inherited_env_changes("unknown", |_| false, environment())),
            [
                "CODEX_HOME",
                "DBUS_SESSION_BUS_ADDRESS",
                "GH_TOKEN",
                "OPENAI_API_KEY",
                "OPENAI_BASE_URL"
            ]
        );
    }

    /// A name the launcher already set or removed is its decision; a
    /// per-drive directory of Windows is the shell's.
    #[test]
    fn decided_names_and_drive_directories_are_left_alone() {
        let environment = parent(&[("GH_TOKEN", "t"), ("SSH_AUTH_SOCK", "/s"), ("=C:", "C:\\")]);
        let changes = inherited_env_changes("claude", |name| name == "GH_TOKEN", environment);
        assert_eq!(removed(&changes), ["SSH_AUTH_SOCK"]);
    }

    /// A preload keeps exactly Agent Harbor's own injection libraries: a list
    /// of only those is left as it is, a mixed one is cut down to them, and
    /// one with none of them is removed.
    #[test]
    fn a_preload_keeps_only_agent_harbors_own_libraries() {
        assert!(is_agent_harbor_injection(
            "/nix/store/x-ah/lib/libah_command_trace_shim.so"
        ));
        assert!(is_agent_harbor_injection(
            "/opt/ah/libah_command_trace_shim.dylib"
        ));
        assert!(is_agent_harbor_injection(
            r"C:\ah\ah_command_trace_shim.dll"
        ));
        assert!(is_agent_harbor_injection(
            "/t/deps/libagentharborfs_interpose_shim-0a1b2c.so"
        ));
        assert!(is_agent_harbor_injection(
            "libah_sandbox_interpose_shim.dylib"
        ));
        assert!(!is_agent_harbor_injection(
            "/opt/libah_command_trace_shim_static.so"
        ));
        assert!(!is_agent_harbor_injection("/opt/libjemalloc.so"));
        assert!(!is_agent_harbor_injection(
            "/opt/evil/libah_command_trace_shim.so.evil"
        ));

        let ours = "/nix/store/x-ah/lib/libah_command_trace_shim.so";
        let interpose = "/nix/store/x-ah/lib/libagentharborfs_interpose_shim.so";
        let only_ours = format!("{interpose}:{ours}");
        assert_eq!(
            inherited_env_changes("claude", |_| false, parent(&[("LD_PRELOAD", &only_ours)])),
            []
        );
        let mixed = format!("{ours} /opt/libforeign.so:{interpose}");
        assert_eq!(
            inherited_env_changes("claude", |_| false, parent(&[("LD_PRELOAD", &mixed)])),
            [InheritedEnvChange::Set(
                "LD_PRELOAD".into(),
                format!("{ours}:{interpose}").into()
            )]
        );
        assert_eq!(
            removed(&inherited_env_changes(
                "claude",
                |_| false,
                parent(&[("DYLD_INSERT_LIBRARIES", "/opt/libforeign.dylib")])
            )),
            ["DYLD_INSERT_LIBRARIES"]
        );
        // dyld splits only at colons: the bundled shim's path, which has a
        // space in it, is one entry, kept whole.
        let bundled =
            "/Applications/Agent Harbor.app/Contents/Frameworks/libah_command_trace_shim.dylib";
        assert_eq!(
            inherited_env_changes(
                "claude",
                |_| false,
                parent(&[("DYLD_INSERT_LIBRARIES", bundled)])
            ),
            []
        );
        let bundled_and_foreign = format!("{bundled}:/opt/libforeign.dylib");
        assert_eq!(
            inherited_env_changes(
                "claude",
                |_| false,
                parent(&[("DYLD_INSERT_LIBRARIES", &bundled_and_foreign)])
            ),
            [InheritedEnvChange::Set(
                "DYLD_INSERT_LIBRARIES".into(),
                bundled.into()
            )]
        );
    }

    /// The shared list: everything configuration may set, an agent may also
    /// inherit, and neither list repeats the other or a preload variable.
    #[test]
    fn the_base_allowlist_extends_the_launch_allowlist() {
        for name in LAUNCH_ENV_ALLOWLIST {
            assert!(inherited_env_allowed(name, &[]), "{name}");
        }
        for name in INHERITED_ENV_ALLOWLIST {
            assert!(
                !LAUNCH_ENV_ALLOWLIST.contains(name),
                "{name} is listed twice"
            );
            assert!(!PRELOAD_ENV.contains(name), "{name}");
            assert!(inherited_env_allowed(name, &[]), "{name}");
        }
        let mut names = INHERITED_ENV_ALLOWLIST.to_vec();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(
            names.len(),
            before,
            "INHERITED_ENV_ALLOWLIST has a duplicate"
        );
        for name in [
            "GH_TOKEN",
            "SSH_AUTH_SOCK",
            "AWS_SECRET_ACCESS_KEY",
            "NODE_OPTIONS",
        ] {
            assert!(!inherited_env_allowed(name, &[]), "{name}");
        }
    }

    /// Each launcher keeps its own variables from the shared launcher table,
    /// and no other launcher's.
    #[test]
    fn launcher_variables_come_from_the_launcher_table() {
        let claude = agent_owned_env("claude");
        for name in [
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            "CLAUDE_CONFIG_DIR",
        ] {
            assert!(claude.contains(&name), "claude lacks {name}");
        }
        assert!(!claude.contains(&"OPENAI_BASE_URL"));
        let codex = agent_owned_env("codex");
        for name in [
            "OPENAI_BASE_URL",
            "OPENAI_API_BASE",
            "CODEX_HOME",
            "CODEX_API_BASE",
        ] {
            assert!(codex.contains(&name), "codex lacks {name}");
        }
        assert!(!codex.contains(&"GH_TOKEN") && !codex.contains(&"ANTHROPIC_BASE_URL"));
        for agent in [
            "claude",
            "codex",
            "gemini",
            "copilot",
            "cursor-cli",
            "opencode",
            "amp",
            "grok",
            "muse",
            "minimax-code",
            "qwen",
            "goose",
            "zcode",
        ] {
            assert!(
                !agent_owned_env(agent).is_empty(),
                "{agent} owns no variable"
            );
            // The shared `EVERY`, `PROXY` and `AH` rows are never an anchor.
            assert!(!agent_owned_env(agent).contains(&"HOME"), "{agent}");
        }
    }

    /// Codex's tool commands get the base allowlist and the `AH_` state, and
    /// none of Codex's own credentials or launcher variables.
    #[test]
    fn the_codex_tool_policy_is_the_base_allowlist() {
        let include_only = codex_tool_env_include_only();
        for pattern in ["PATH", "HOME", "TERM", "LANG", "LC_*", "AH_*", "LD_PRELOAD"] {
            assert!(include_only.iter().any(|p| p == pattern), "{pattern}");
        }
        for name in agent_inherited_env("codex") {
            assert!(!include_only.iter().any(|p| p == name), "{name}");
        }
        let private = "AH_CODEX_OPENAI_ACCESS_TOKEN";
        let [flag, policy, exclude_flag, exclude] = codex_tool_env_policy_args(&[private]);
        assert_eq!([flag.as_str(), exclude_flag.as_str()], ["-c", "-c"]);
        let toml_list = |entry: &str, expected_path: &str| -> Vec<String> {
            let (path, value) = entry.split_once('=').expect("an override");
            assert_eq!(path, expected_path);
            let parsed: toml::Table = toml::from_str(&format!("v = {value}")).expect("TOML");
            parsed["v"]
                .as_array()
                .expect("a list")
                .iter()
                .map(|item| item.as_str().expect("a string").to_string())
                .collect()
        };
        assert_eq!(
            toml_list(&policy, "shell_environment_policy.include_only"),
            include_only
        );
        // `AH_*` would keep the token Codex's own provider reads; the exclude,
        // which Codex applies first, takes it out.
        assert_eq!(
            toml_list(&exclude, "shell_environment_policy.exclude"),
            [private]
        );
        // The session's own token, a Manager's server credential, and the
        // AgentHarborFS branch reach the commands the model runs.
        for pattern in ["AH_SESSION_TOKEN", "AH_JWT", "AGENTHARBORFS_*"] {
            assert!(include_only.iter().any(|p| p == pattern), "{pattern}");
        }
    }
}
