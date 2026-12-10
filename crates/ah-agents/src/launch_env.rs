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
/// Windows. It leaves out the sandbox's variables that make a program load a
/// library or a module from a directory they name ([`CODE_LOADING_PATH_ENV`]).
/// The prefix rules and the `AH_` rule are [`INHERITED_ENV_PREFIXES`]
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
    // when `__NIXOS_SET_ENVIRONMENT_DONE` is missing. `LIBEXEC_PATH` names
    // helper programs, as `PATH` does; the rest name data files. The
    // library and module search paths are not here ([`CODE_LOADING_PATH_ENV`]).
    "NIX_PROFILES",
    "__NIXOS_SET_ENVIRONMENT_DONE",
    "LIBEXEC_PATH",
    "FONTCONFIG_FILE",
    "FONTCONFIG_PATH",
    "GSETTINGS_SCHEMAS_PATH",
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
/// as far as they name, by path, one of Agent Harbor's own injection
/// libraries that Agent Harbor itself resolves
/// ([`trusted_injection_libraries`]).
pub const PRELOAD_ENV: &[&str] = &["LD_PRELOAD", "DYLD_INSERT_LIBRARIES"];

/// The variables that make a program load a library or a module from the
/// directories (or the module list) they name: the dynamic loader's search
/// path, GLib's GIO modules and GObject typelibs (a typelib names the library
/// it binds), GTK's module path and module list, GdkPixbuf's loader list, and
/// Qt's plugin and QML import paths. The Linux sandbox of `ah agent start`
/// passes most of them through, but no agent inherits one: like a preload
/// ([`PRELOAD_ENV`]) each would let the process that launches the agent run
/// its own code inside it, with the agent's credentials. A launcher that
/// needs one sets it itself, which stands.
pub const CODE_LOADING_PATH_ENV: &[&str] = &[
    "LD_LIBRARY_PATH",
    "DYLD_LIBRARY_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "GIO_EXTRA_MODULES",
    "GI_TYPELIB_PATH",
    "GTK_PATH",
    "GTK_MODULES",
    "GDK_PIXBUF_MODULE_FILE",
    "QT_PLUGIN_PATH",
    "QML2_IMPORT_PATH",
];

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

/// Whether a file name (or the last component of a path) is the name of one
/// of Agent Harbor's own injection libraries, in any platform's spelling
/// (`lib<stem>.so`, `lib<stem>.dylib`, `<stem>.dll`) or as Cargo's
/// hash-suffixed copy under `deps/` (`lib<stem>-<hash>.so`). A name alone
/// says nothing about where the file came from: an inherited preload keeps
/// only the files [`trusted_injection_libraries`] resolves.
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

/// The system library directories `ah-cli` resolves an interpose shim in
/// (`sandbox::find_shim_library`): root-owned on the systems that have them.
const SYSTEM_INJECTION_DIRS: &[&str] = &["/usr/local/lib", "/run/current-system/sw/lib"];

/// The files of Agent Harbor's own injection libraries that an inherited
/// preload list ([`PRELOAD_ENV`]) may keep: the ones installed where Agent
/// Harbor itself resolves them, never a file a preload merely names. Each is
/// canonical, so an entry is compared by the file it names through any
/// symlink.
///
/// They are each one installed beside the running executable, where
/// `pty_running_agent::find_command_trace_shim` and `ah-cli`'s
/// `find_command_trace_shim` and `find_shim_library` look (`<bin>/`,
/// `<bin>/../`, `<bin>/../lib/`, `<bin>/../deps/`: the layouts of
/// `nix/packages.nix`, `nix/macos-app.nix` and a Cargo build), and each one in
/// [`SYSTEM_INJECTION_DIRS`]. Nothing the launching process's own environment
/// decides vouches for a library: not the variables that name a shim
/// (`AH_CMDTRACE_SHIM_PATH`, `AH_SANDBOX_TOOLS_DIR`), and not the libraries
/// loaded into this process, which the loader took from the very preload
/// being cut down. A session's shim loaded into the launching process needs
/// no inherited entry either: it propagates itself onto every process the
/// launching process starts, the agent included, so a nested session's agent
/// still loads that one copy (`specs/Command-Execution-Tracing.md`, "Several
/// copies of the shim"; `stackable-hooks`' `auto_propagation`).
#[must_use]
pub fn trusted_injection_libraries() -> Vec<std::path::PathBuf> {
    trusted_injection_libraries_in(
        std::env::current_exe().ok().as_deref(),
        SYSTEM_INJECTION_DIRS.iter().map(std::path::Path::new),
    )
}

/// [`trusted_injection_libraries`] for a given executable and system
/// directories: split out so the choice can be tested against an
/// installation laid out in a temporary directory.
#[must_use]
pub fn trusted_injection_libraries_in<'a>(
    exe: Option<&std::path::Path>,
    system_dirs: impl IntoIterator<Item = &'a std::path::Path>,
) -> Vec<std::path::PathBuf> {
    // The executable as it was started and as it resolves: a profile's
    // `bin/ah` may be a symlink into the package whose `lib/` holds the shim.
    let exes: Vec<std::path::PathBuf> = exe
        .into_iter()
        .flat_map(|exe| [Some(exe.to_path_buf()), std::fs::canonicalize(exe).ok()])
        .flatten()
        .collect();
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    for exe in &exes {
        let Some(dir) = exe.parent() else {
            continue;
        };
        dirs.push(dir.to_path_buf());
        if let Some(parent) = dir.parent() {
            dirs.push(parent.to_path_buf());
            dirs.push(parent.join("lib"));
            dirs.push(parent.join("deps"));
        }
    }
    dirs.extend(system_dirs.into_iter().map(std::path::Path::to_path_buf));
    dirs.sort();
    dirs.dedup();
    let mut trusted: Vec<std::path::PathBuf> = dirs
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_agent_harbor_injection)
        })
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .filter(|path| path.is_file())
        .collect();
    trusted.sort();
    trusted.dedup();
    trusted
}

/// The one of the `trusted` files ([`trusted_injection_libraries`]) a preload
/// entry names through any symlink, if any. An entry that is not an absolute
/// path never names a file by itself (the loader searches for a bare name,
/// through `LD_LIBRARY_PATH` among others, and resolves a relative one
/// against the agent's working directory), and the loader reads an entry
/// with a `$` in it as another path than the one checked here: glibc's
/// `ld.so` expands `$ORIGIN`, `$LIB` and `$PLATFORM` in `LD_PRELOAD`
/// (ld.so(8), "Dynamic string tokens"). Neither is ever kept.
fn trusted_injection_file<'a>(
    entry: &str,
    trusted: &'a [std::path::PathBuf],
) -> Option<&'a std::path::PathBuf> {
    let path = std::path::Path::new(entry);
    if entry.contains('$') || !path.is_absolute() {
        return None;
    }
    let file = std::fs::canonicalize(path).ok()?;
    trusted.iter().find(|trusted| **trusted == file)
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
/// ([`inherited_env_changes`]). A library or module search path
/// ([`CODE_LOADING_PATH_ENV`]) is never inherited, whatever list names it.
#[must_use]
pub fn inherited_env_allowed(name: &str, own: &[&str]) -> bool {
    if listed(CODE_LOADING_PATH_ENV, name) {
        return false;
    }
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
/// ([`PRELOAD_ENV`]) cut down to the entries that name one of the `trusted`
/// files ([`trusted_injection_libraries`]), or removed when it names none. A
/// name `decided` reports — one the command already sets or removes — is the
/// launcher's own decision and is left alone, as is a Windows per-drive
/// directory (`=C:`), which only the shell reads.
pub fn inherited_env_changes(
    agent: &str,
    decided: impl Fn(&str) -> bool,
    parent: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    trusted: &[std::path::PathBuf],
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
            if let Some(change) = reduced_preload(&name, &value, trusted) {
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

/// A preload list cut down to the `trusted` files its entries name, each
/// written as that file's canonical path and once: `None` when that is the
/// value as it stands (nothing to change), a removal when no entry names
/// one, otherwise the kept files joined with colons, which both loaders read.
///
/// The agent's loader must read exactly the files checked here. Each list is
/// therefore split as its loader splits it: `LD_PRELOAD` at colons and spaces
/// only (glibc's `ld.so` splits with `strcspn(p, " :")`; ld.so(8),
/// <https://man7.org/linux/man-pages/man8/ld.so.8.html>, and
/// `stackable_hooks::latched_env::is_injection_separator`), so a tab or a
/// no-break space stays inside an entry as it does for the loader;
/// `DYLD_INSERT_LIBRARIES` at colons only (dyld(1)), so a macOS path with a
/// space in it (`/Applications/Agent Harbor.app/…`) stays one entry. An entry
/// the loader would read as another path is refused
/// ([`trusted_injection_file`]), and what is kept is the canonical path, not
/// the entry's spelling, so no symlink along the entry's path can be pointed
/// at another file between this check and any later load in the agent's
/// process tree. A trusted file whose own path the loader would split or
/// expand is not kept either.
fn reduced_preload(
    name: &std::ffi::OsStr,
    value: &std::ffi::OsStr,
    trusted: &[std::path::PathBuf],
) -> Option<InheritedEnvChange> {
    let Some(text) = value.to_str() else {
        return Some(InheritedEnvChange::Remove(name.to_os_string()));
    };
    let splits_at_spaces = name != "DYLD_INSERT_LIBRARIES";
    let separator = |c: char| c == ':' || (splits_at_spaces && c == ' ');
    let mut kept: Vec<&str> = Vec::new();
    for entry in text.split(separator).filter(|entry| !entry.is_empty()) {
        let Some(file) = trusted_injection_file(entry, trusted).and_then(|file| file.to_str())
        else {
            continue;
        };
        if !file.contains(separator) && !file.contains('$') && !kept.contains(&file) {
            kept.push(file);
        }
    }
    let reduced = kept.join(":");
    if reduced == text {
        None
    } else if kept.is_empty() {
        Some(InheritedEnvChange::Remove(name.to_os_string()))
    } else {
        Some(InheritedEnvChange::Set(name.to_os_string(), reduced.into()))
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
    let parent: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os().collect();
    // Only a preload needs the trusted files, which take a directory scan.
    let preloads = parent
        .iter()
        .any(|(name, _)| name.to_str().is_some_and(|name| listed(PRELOAD_ENV, name)));
    let trusted = if preloads {
        trusted_injection_libraries()
    } else {
        Vec::new()
    };
    let changes = inherited_env_changes(
        agent,
        |name| decided.iter().any(|set| same_env_name(set, name)),
        parent,
        &trusted,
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

/// What the Codex configuration overrides among a launch's arguments leave in
/// Codex's `shell_environment_policy` that the launcher combines with its own
/// ([`configured_codex_tool_policy`], [`codex_tool_env_policy_args`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfiguredToolPolicy {
    /// The configured `exclude` patterns, which extend the launcher's.
    pub exclude: Vec<String>,
    /// The configured `include_only` patterns, which narrow the launcher's;
    /// empty when none is configured (Codex then filters nothing by it).
    pub include_only: Vec<String>,
}

/// A pattern no variable's name matches, for an `include_only` that must keep
/// nothing: Codex reads an empty `include_only` as no filter at all, and the
/// empty pattern matches only an empty name, which no variable has. A name
/// runs up to the first `=` after the first character of its entry, on Unix
/// and on Windows alike (Rust's `std::env::vars`), so it is never empty. It
/// can start with `=` (Windows names its per-drive directories `=C:` and the
/// like) and even be `=` alone (an entry `==x`), which is why `=` is not this
/// pattern.
const NO_VARIABLE_PATTERN: &str = "";

/// The `-c` overrides that set Codex's `shell_environment_policy` to the base
/// allowlist ([`codex_tool_env_include_only`]) minus `private`, the names the
/// Codex launcher passes Codex a credential in that the `AH_*` pattern would
/// otherwise keep (the bearer token of its HTTP-only ChatGPT provider), and
/// combined with the policy configuration gave Codex
/// ([`configured_codex_tool_policy`]): the configured `exclude` extends the
/// launcher's, and a configured `include_only` narrows the launcher's to the
/// names both keep ([`narrowed_include_only`]). Codex applies `exclude`
/// before `include_only`, whatever their order on the command line.
/// `inherit` is left at Codex's
/// default (`all`) on purpose: Codex puts its own `apply_patch` alias
/// directory on its `PATH` when it starts (`codex-rs/arg0`), and only an
/// inherited `PATH` carries it to the commands it runs; `include_only` then
/// keeps nothing outside the allowlist. Codex's default excludes (`*KEY*`,
/// `*SECRET*`, `*TOKEN*`) stay off, as Codex ships them: they would also take
/// the session's own `AH_SESSION_TOKEN`, which the base allowlist keeps for
/// the `ah` commands run inside the session, and `include_only` already
/// leaves out Codex's credentials.
///
/// A later write of a key on Codex's command line replaces an earlier one,
/// and a write of the whole table replaces the table, so the launcher passes
/// these again after the configured overrides whenever those write the
/// policy: configuration can narrow what a command the model runs receives
/// (`inherit`, `ignore_default_excludes`, more `exclude`, a narrower
/// `include_only`), never widen it.
#[must_use]
pub fn codex_tool_env_policy_args(
    private: &[&str],
    configured: &ConfiguredToolPolicy,
) -> [String; 4] {
    let launcher = codex_tool_env_include_only();
    let include_only = if configured.include_only.is_empty() {
        launcher
    } else {
        narrowed_include_only(&launcher, &configured.include_only)
    };
    let mut exclude: Vec<&str> = Vec::with_capacity(private.len() + configured.exclude.len());
    for name in private.iter().copied().chain(configured.exclude.iter().map(String::as_str)) {
        if !exclude.contains(&name) {
            exclude.push(name);
        }
    }
    [
        "-c".to_string(),
        format!(
            "shell_environment_policy.include_only=[{}]",
            toml_string_list(include_only.iter().map(String::as_str))
        ),
        "-c".to_string(),
        format!(
            "shell_environment_policy.exclude=[{}]",
            toml_string_list(exclude.into_iter())
        ),
    ]
}

/// The patterns of `launcher`, the launcher's `include_only`, narrowed to the
/// names `configured`, a configured `include_only`, also keeps, as Codex
/// matches them (`*` any run of characters, `?` any one, compared without
/// case): one list whose names are the ones both keep, since Codex holds one
/// `include_only`. A launcher name is kept when a configured pattern matches
/// it; a launcher prefix pattern (`AH_*`) when a configured pattern matches
/// every name it does (`*`, `A*`); a configured pattern when every name it
/// matches is the launcher's (`AH_DEBUG*` under `AH_*`, or a launcher name).
/// Where the two only overlap in part (`*_TOKEN` against `AH_*`) the overlap
/// is left out, which narrows further and widens nothing; so is a launcher
/// pattern with a wildcard anywhere but at its end, unless a configured
/// pattern spells it or is all `*`. The launcher's patterns are kept as they
/// are written (its `HTTP_PROXY` and `http_proxy` both), and a configured
/// pattern one already kept spells, in any case, is not added again. When
/// nothing is left, the list keeps nothing ([`NO_VARIABLE_PATTERN`]).
#[must_use]
pub fn narrowed_include_only(launcher: &[String], configured: &[String]) -> Vec<String> {
    let is_glob = |pattern: &str| pattern.contains(['*', '?']);
    // A pattern's leading run of plain characters: every name it matches
    // starts with the run.
    let literal_run =
        |pattern: &str| pattern.split(['*', '?']).next().unwrap_or_default().to_string();
    // A launcher prefix pattern (`AH_*`) as its prefix (`AH_`).
    let prefix_of = |pattern: &str| -> Option<String> {
        pattern.strip_suffix('*').filter(|prefix| !is_glob(*prefix)).map(str::to_string)
    };
    let launcher_prefixes: Vec<String> =
        launcher.iter().filter_map(|pattern| prefix_of(pattern.as_str())).collect();
    let mut narrowed: Vec<String> = launcher
        .iter()
        .filter(|ours| match prefix_of(ours.as_str()) {
            // Kept whole when a configured pattern is a plain run and a
            // single `*` that every name with this prefix matches.
            Some(prefix) => configured.iter().any(|wanted| {
                let run = literal_run(wanted.as_str());
                wanted.len() == run.len() + 1
                    && wanted.ends_with('*')
                    && starts_with_ignoring_case(&prefix, &run)
            }),
            // Matching one pattern against another as if it were a name
            // only holds for a name: `A?B` "matches" `A*B`, which keeps far
            // more. Such a pattern is kept only where nothing is narrowed.
            None if is_glob(ours.as_str()) => configured.iter().any(|wanted| {
                wanted.eq_ignore_ascii_case(ours)
                    || (!wanted.is_empty() && wanted.chars().all(|c| c == '*'))
            }),
            None => configured.iter().any(|wanted| codex_pattern_matches(wanted, ours)),
        })
        .cloned()
        .collect();
    for wanted in configured {
        let within = if is_glob(wanted.as_str()) {
            let run = literal_run(wanted.as_str());
            launcher_prefixes.iter().any(|prefix| starts_with_ignoring_case(&run, prefix))
        } else {
            launcher.iter().any(|ours| codex_pattern_matches(ours, wanted))
        };
        if within && !narrowed.iter().any(|kept| kept.eq_ignore_ascii_case(wanted)) {
            narrowed.push(wanted.clone());
        }
    }
    if narrowed.is_empty() {
        narrowed.push(NO_VARIABLE_PATTERN.to_string());
    }
    narrowed
}

/// Whether `text` starts with `prefix`, compared without ASCII case.
fn starts_with_ignoring_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Whether Codex's `shell_environment_policy` `pattern` matches the variable
/// `name`: `*` matches any run of characters, `?` any one, and letters match
/// without case (Codex's `EnvironmentVariablePattern`, a case-insensitive
/// `wildmatch::WildMatchPattern<'*', '?'>`).
fn codex_pattern_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    // The iterative glob match: on a mismatch, let the last `*` swallow one
    // more character of the name and try again from there.
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == '?' || same(c, name[n]) => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((star_p, star_n)) => {
                    p = star_p + 1;
                    n = star_n + 1;
                    star = Some((star_p, star_n + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// The `shell_environment_policy` the Codex configuration overrides among
/// `args` (`-c X`, `--config X`, `-cX`, `--config=X`) leave for the launcher
/// to combine with its own: its `exclude` and `include_only`, after the
/// overrides are applied in order as Codex applies them
/// (`codex-rs/common/src/config_override.rs`): a later write of a key
/// replaces it, and a write of the whole `shell_environment_policy` table
/// replaces the table. `None` when no override among `args` writes the policy
/// at all, so the launcher's own policy, passed before them, stands as it is.
/// A value that is not TOML, which Codex reads as a bare string and then
/// refuses, contributes nothing.
#[must_use]
pub fn configured_codex_tool_policy(args: &[String]) -> Option<ConfiguredToolPolicy> {
    let mut written = false;
    let mut policy = ConfiguredToolPolicy::default();
    for text in codex_config_overrides(args) {
        let Some((path, raw)) = text.split_once('=') else {
            continue;
        };
        let path: Vec<&str> =
            path.split('.').map(|segment| segment.trim().trim_matches('"')).collect();
        if path.first() != Some(&"shell_environment_policy") {
            continue;
        }
        written = true;
        let value = toml::from_str::<toml::Table>(&format!("value = {raw}"))
            .ok()
            .and_then(|mut table| table.remove("value"));
        let names = |value: Option<&toml::Value>| -> Vec<String> {
            value
                .and_then(toml::Value::as_array)
                .map(|items| {
                    items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect()
                })
                .unwrap_or_default()
        };
        match &path[1..] {
            [] => {
                let table = value.as_ref();
                policy = ConfiguredToolPolicy {
                    exclude: names(table.and_then(|table| table.get("exclude"))),
                    include_only: names(table.and_then(|table| table.get("include_only"))),
                };
            }
            ["exclude"] => policy.exclude = names(value.as_ref()),
            ["include_only"] => policy.include_only = names(value.as_ref()),
            _ => {}
        }
    }
    written.then_some(policy)
}

/// The values of the Codex configuration overrides among `args`, in order.
fn codex_config_overrides(args: &[String]) -> Vec<&str> {
    let mut values = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if matches!(arg, "-c" | "--config") {
            if let Some(value) = args.get(index + 1) {
                values.push(value.as_str());
            }
            index += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--config=") {
            values.push(value);
        } else if let Some(value) = arg.strip_prefix("-c").filter(|value| !value.is_empty()) {
            values.push(value);
        }
        index += 1;
    }
    values
}

/// `items` as the inside of a TOML array of basic strings
/// (<https://toml.io/en/v1.0.0#string>): a configured name is the operator's
/// text, and Rust's `Debug` quoting differs from TOML's for control and
/// non-ASCII characters, so each is escaped as TOML escapes it.
fn toml_string_list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items.map(toml_basic_string).collect::<Vec<_>>().join(",")
}

/// `text` as a TOML basic string: the quotation mark, the backslash and the
/// control characters escaped, everything else as it is.
fn toml_basic_string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            control if control.is_control() => {
                quoted.push_str(&format!("\\u{:04X}", u32::from(control)));
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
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
            // Search paths that would make the agent load the parent's code.
            ("LD_LIBRARY_PATH", "/opt/evil/lib"),
            ("GTK_PATH", "/opt/evil/gtk"),
            ("GTK_MODULES", "evil-module"),
            ("QT_PLUGIN_PATH", "/opt/evil/qt"),
        ]);
        let changes = inherited_env_changes("claude", |_| false, environment, &[]);
        assert_eq!(
            removed(&changes),
            [
                "AH_SAFETY_DESCRIPTOR_KEY",
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "GH_TOKEN",
                "GTK_MODULES",
                "GTK_PATH",
                "LD_LIBRARY_PATH",
                "LD_PRELOAD",
                "NODE_OPTIONS",
                "OPENAI_API_KEY",
                "QT_PLUGIN_PATH",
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
            removed(&inherited_env_changes(
                "copilot",
                |_| false,
                environment(),
                &[]
            )),
            [
                "CODEX_HOME",
                "DBUS_SESSION_BUS_ADDRESS",
                "OPENAI_API_KEY",
                "OPENAI_BASE_URL"
            ]
        );
        assert_eq!(
            removed(&inherited_env_changes(
                "codex",
                |_| false,
                environment(),
                &[]
            )),
            ["DBUS_SESSION_BUS_ADDRESS", "GH_TOKEN"]
        );
        assert_eq!(
            removed(&inherited_env_changes(
                "cursor-gui",
                |_| false,
                environment(),
                &[]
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
            removed(&inherited_env_changes(
                "unknown",
                |_| false,
                environment(),
                &[]
            )),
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
        let changes = inherited_env_changes("claude", |name| name == "GH_TOKEN", environment, &[]);
        assert_eq!(removed(&changes), ["SSH_AUTH_SOCK"]);
    }

    /// The names of Agent Harbor's injection libraries, in every spelling.
    #[test]
    fn injection_library_names_are_recognised() {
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
    }

    /// Create `path` (and its directories) as an empty file.
    fn touch(path: &std::path::Path) -> std::path::PathBuf {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("create directory");
        std::fs::write(path, b"").expect("create file");
        std::fs::canonicalize(path).expect("canonical path")
    }

    /// The libraries Agent Harbor trusts are the ones installed where it
    /// resolves them itself: beside the running executable (the package's
    /// `lib/`, the executable's own directory) or in a system library
    /// directory. A file with a shim's name anywhere else, and any library
    /// that is not an injection library, is not. (Nor is a library loaded
    /// into this process: `tests/launch_env_inheritance.rs` loads one.)
    #[test]
    fn trusted_injection_libraries_are_the_ones_agent_harbor_resolves() {
        let root = tempfile::tempdir().expect("temporary directory");
        let root = std::fs::canonicalize(root.path()).expect("canonical root");
        let exe = touch(&root.join("pkg/bin/ah"));
        let shim = touch(&root.join("pkg/lib/libah_command_trace_shim.so"));
        let interpose = touch(&root.join("pkg/lib/libagentharborfs_interpose_shim.so"));
        let beside = touch(&root.join("pkg/bin/libah_sandbox_interpose_shim.so"));
        touch(&root.join("pkg/lib/libjemalloc.so"));
        let system_shim = touch(&root.join("system/lib/libah_command_trace_shim.so"));
        touch(&root.join("session/libah_command_trace_shim.so"));
        touch(&root.join("elsewhere/libah_command_trace_shim.so"));

        let trusted =
            trusted_injection_libraries_in(Some(&exe), [root.join("system/lib").as_path()]);
        let mut expected = vec![shim, interpose, beside, system_shim];
        expected.sort();
        assert_eq!(trusted, expected);
        assert!(trusted_injection_libraries_in(None, []).is_empty());
    }

    /// A preload keeps exactly the trusted files its entries name: a list of
    /// only those is left as it is, a mixed one is cut down to them, and one
    /// with none of them is removed. A library with a shim's file name that
    /// Agent Harbor did not resolve is foreign, as is a bare name the loader
    /// would search for. What is kept is the file the loader will read: the
    /// canonical path, split as the loader splits the list, never an entry
    /// the loader would read as another path.
    #[test]
    fn a_preload_keeps_only_agent_harbors_own_libraries() {
        let root = tempfile::tempdir().expect("temporary directory");
        let root = std::fs::canonicalize(root.path()).expect("canonical root");
        let exe = touch(&root.join("pkg/bin/ah"));
        let ours = touch(&root.join("pkg/lib/libah_command_trace_shim.so"));
        let interpose = touch(&root.join("pkg/lib/libagentharborfs_interpose_shim.so"));
        let impostor = touch(&root.join("tmp/x/libah_command_trace_shim.so"));
        let foreign = touch(&root.join("opt/libforeign.so"));
        let trusted = trusted_injection_libraries_in(Some(&exe), []);
        let (ours, interpose, impostor, foreign) = (
            ours.to_str().expect("UTF-8"),
            interpose.to_str().expect("UTF-8"),
            impostor.to_str().expect("UTF-8"),
            foreign.to_str().expect("UTF-8"),
        );
        let changes = |name: &str, value: &str| {
            inherited_env_changes("claude", |_| false, parent(&[(name, value)]), &trusted)
        };

        assert_eq!(changes("LD_PRELOAD", &format!("{interpose}:{ours}")), []);
        assert_eq!(
            changes("LD_PRELOAD", &format!("{ours} {foreign}:{interpose}")),
            [InheritedEnvChange::Set(
                "LD_PRELOAD".into(),
                format!("{ours}:{interpose}").into()
            )]
        );
        // The shim's name in a directory Agent Harbor never resolves.
        assert_eq!(removed(&changes("LD_PRELOAD", impostor)), ["LD_PRELOAD"]);
        assert_eq!(
            changes("LD_PRELOAD", &format!("{impostor}:{ours}")),
            [InheritedEnvChange::Set("LD_PRELOAD".into(), ours.into())]
        );
        // A bare name or a relative path names no file by itself.
        assert_eq!(
            removed(&changes("LD_PRELOAD", "libah_command_trace_shim.so")),
            ["LD_PRELOAD"]
        );
        assert_eq!(
            removed(&changes(
                "LD_PRELOAD",
                "pkg/lib/libah_command_trace_shim.so"
            )),
            ["LD_PRELOAD"]
        );
        assert_eq!(
            removed(&changes("DYLD_INSERT_LIBRARIES", foreign)),
            ["DYLD_INSERT_LIBRARIES"]
        );
        // Each file once.
        assert_eq!(
            changes("LD_PRELOAD", &format!("{ours}:{ours}")),
            [InheritedEnvChange::Set("LD_PRELOAD".into(), ours.into())]
        );
        // ld.so splits only at colons and spaces: a tab joins two paths into
        // one entry, which names no file, as it does for the loader.
        assert_eq!(
            removed(&changes("LD_PRELOAD", &format!("{ours}\t{interpose}"))),
            ["LD_PRELOAD"]
        );
        #[cfg(unix)]
        {
            let symlink = |target: &str, link: &std::path::Path| {
                std::fs::create_dir_all(link.parent().expect("a parent"))
                    .expect("create directory");
                std::os::unix::fs::symlink(target, link).expect("symlink");
            };
            // A path that reaches the installed file through a symlink is that
            // file, and the agent is given the file, not the link, which
            // could be pointed elsewhere after this check.
            let link = root.join("profile/lib/libah_command_trace_shim.so");
            symlink(ours, &link);
            assert_eq!(
                changes("LD_PRELOAD", link.to_str().expect("UTF-8")),
                [InheritedEnvChange::Set("LD_PRELOAD".into(), ours.into())]
            );
            // The loader expands `$LIB` (to `lib64`, …): a directory literally
            // named `$LIB` that leads to the installed file does not make the
            // entry the loader reads that file.
            let token_dir = root.join("t/$LIB");
            symlink(root.join("pkg/lib").to_str().expect("UTF-8"), &token_dir);
            let token_entry = token_dir.join("libah_command_trace_shim.so");
            assert!(
                std::fs::canonicalize(&token_entry)
                    .is_ok_and(|file| file == std::path::Path::new(ours))
            );
            assert_eq!(
                removed(&changes("LD_PRELOAD", token_entry.to_str().expect("UTF-8"))),
                ["LD_PRELOAD"]
            );
            // A no-break space is not a separator for ld.so: two links to
            // installed files joined by one are one path for the loader,
            // here a library of the parent's own.
            symlink(ours, &root.join("a/d"));
            symlink(interpose, &root.join("b/x.so"));
            let joined = format!("{}/a/d\u{a0}{}/b/x.so", root.display(), root.display());
            touch(std::path::Path::new(&joined));
            assert_eq!(removed(&changes("LD_PRELOAD", &joined)), ["LD_PRELOAD"]);
        }

        // dyld splits only at colons: the bundled shim's path, which has a
        // space in it, is one entry, kept whole.
        let app_exe = touch(&root.join("Agent Harbor.app/Contents/Resources/cli/ah"));
        let bundled = touch(
            &root.join("Agent Harbor.app/Contents/Resources/cli/libah_command_trace_shim.dylib"),
        );
        let bundled = bundled.to_str().expect("UTF-8");
        let trusted = trusted_injection_libraries_in(Some(&app_exe), []);
        let dyld = |value: &str| {
            inherited_env_changes(
                "claude",
                |_| false,
                parent(&[("DYLD_INSERT_LIBRARIES", value)]),
                &trusted,
            )
        };
        assert_eq!(dyld(bundled), []);
        assert_eq!(
            dyld(&format!("{bundled}:{foreign}")),
            [InheritedEnvChange::Set(
                "DYLD_INSERT_LIBRARIES".into(),
                bundled.into()
            )]
        );
    }

    /// A configured `exclude` extends the launcher's own and never replaces
    /// it; the launcher's names come first, and none is repeated.
    #[test]
    fn a_configured_codex_exclude_extends_the_launchers() {
        let private = "AH_CODEX_OPENAI_ACCESS_TOKEN";
        let configured = ConfiguredToolPolicy {
            exclude: vec!["FOO".to_string(), private.to_string(), "AWS_*".to_string()],
            include_only: Vec::new(),
        };
        let [_, _, _, exclude] = codex_tool_env_policy_args(&[private], &configured);
        assert_eq!(
            exclude,
            r#"shell_environment_policy.exclude=["AH_CODEX_OPENAI_ACCESS_TOKEN","FOO","AWS_*"]"#
        );
        // A name that needs TOML escapes survives the round trip.
        let odd = "A\"B\\C\u{1}D é".to_string();
        let configured = ConfiguredToolPolicy {
            exclude: vec![odd.clone()],
            include_only: Vec::new(),
        };
        let [_, _, _, exclude] = codex_tool_env_policy_args(&[], &configured);
        let (_, value) = exclude.split_once('=').expect("an override");
        let parsed: toml::Table = toml::from_str(&format!("v = {value}")).expect("TOML");
        assert_eq!(
            parsed["v"].as_array().expect("a list")[0].as_str(),
            Some(odd.as_str())
        );
    }

    /// Codex's glob: `*` any run (an empty one too), `?` any one character,
    /// letters without case.
    #[test]
    fn codex_patterns_match_as_codex_matches_them() {
        for (pattern, name, expected) in [
            ("*", "ANYTHING", true),
            ("*", "", true),
            ("", "", true),
            ("", "A", false),
            ("AH_*", "AH_", true),
            ("AH_*", "AH", false),
            ("ah_*", "AH_JWT", true),
            ("A?C", "abc", true),
            ("A?C", "AC", false),
            ("*_TOKEN", "AH_SESSION_TOKEN", true),
            ("*_TOKEN", "AH_SESSION_TOKENS", false),
            ("a*b*c", "aXbYc", true),
            ("a*b*c", "aXbYcZ", false),
            ("**", "", true),
            ("PATH", "PATHEXT", false),
        ] {
            assert_eq!(
                codex_pattern_matches(pattern, name),
                expected,
                "{pattern} against {name}"
            );
        }
    }

    /// A configured `include_only` narrows the launcher's to the names both
    /// keep and never widens it: whatever the narrowed list keeps, both
    /// lists keep.
    #[test]
    fn a_configured_codex_include_only_narrows_the_launchers() {
        let launcher = codex_tool_env_include_only();
        let strings = |items: &[&str]| -> Vec<String> {
            items.iter().map(|item| (*item).to_string()).collect()
        };
        assert_eq!(
            narrowed_include_only(&launcher, &strings(&["PATH", "HOME"])),
            ["PATH", "HOME"]
        );
        assert_eq!(narrowed_include_only(&launcher, &strings(&["*"])), launcher);
        assert_eq!(
            narrowed_include_only(&launcher, &strings(&["AH_DEBUG*", "FOO", "path"])),
            ["PATH", "AH_DEBUG*"]
        );
        // Nothing in common keeps nothing, which an empty list would not.
        assert_eq!(
            narrowed_include_only(&launcher, &strings(&["FOO"])),
            [NO_VARIABLE_PATTERN]
        );
        assert!(!codex_pattern_matches(NO_VARIABLE_PATTERN, "="));
        // A launcher pattern with a wildcard inside is not read as a name:
        // `A?B` "matches" the text `A*B`, which keeps `AXXB` too.
        assert_eq!(
            narrowed_include_only(&strings(&["A*B"]), &strings(&["A?B"])),
            [NO_VARIABLE_PATTERN]
        );
        assert_eq!(
            narrowed_include_only(&strings(&["A?C"]), &strings(&["abc"])),
            ["abc"]
        );
        assert_eq!(
            narrowed_include_only(&strings(&["A?C"]), &strings(&["**"])),
            ["A?C"]
        );
        assert_eq!(
            narrowed_include_only(&strings(&["A?C"]), &strings(&["a?c"])),
            ["A?C"]
        );
        let keeps = |patterns: &[String], name: &str| {
            patterns.iter().any(|pattern| codex_pattern_matches(pattern, name))
        };
        let names = [
            "PATH",
            "HOME",
            "path",
            "LC_ALL",
            "LC_PAPER",
            "AH_JWT",
            "AH_SESSION_TOKEN",
            "AH_DEBUG_PROBE",
            "AH_CODEX_OPENAI_ACCESS_TOKEN",
            "AGENTHARBORFS_BRANCH_ID",
            "OPENAI_API_KEY",
            "GH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "FOO",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "=",
        ];
        for configured in [
            strings(&["PATH", "HOME"]),
            strings(&["*"]),
            strings(&["*_TOKEN"]),
            strings(&["A*", "L?_*"]),
            strings(&["AH_DEBUG*", "FOO", "path", "LD_*"]),
            strings(&["FOO"]),
        ] {
            let narrowed = narrowed_include_only(&launcher, &configured);
            assert!(!narrowed.is_empty(), "{configured:?}");
            for name in names {
                if keeps(&narrowed, name) {
                    assert!(
                        keeps(&launcher, name) && keeps(&configured, name),
                        "{configured:?} narrowed to {narrowed:?} keeps {name}"
                    );
                }
            }
        }
        // Exact names both keep stay.
        let narrowed = narrowed_include_only(&launcher, &strings(&["*_TOKEN"]));
        assert!(keeps(&narrowed, "AH_SESSION_TOKEN"), "{narrowed:?}");
        assert!(!keeps(&narrowed, "GH_TOKEN"), "{narrowed:?}");
        // The configured policy reaches the overrides the launcher writes.
        let configured = ConfiguredToolPolicy {
            exclude: Vec::new(),
            include_only: strings(&["PATH", "HOME"]),
        };
        let [_, include_only, _, _] = codex_tool_env_policy_args(&[], &configured);
        assert_eq!(
            include_only,
            r#"shell_environment_policy.include_only=["PATH","HOME"]"#
        );
    }

    /// The `exclude` and `include_only` the configured overrides leave
    /// Codex's policy with, applied in order as Codex applies them, in every
    /// spelling of the flag.
    #[test]
    fn the_configured_codex_policy_follows_codex_override_order() {
        let args = |items: &[&str]| -> Vec<String> {
            items.iter().map(|item| (*item).to_string()).collect()
        };
        let configured_codex_tool_exclude =
            |args: &[String]| configured_codex_tool_policy(args).map(|policy| policy.exclude);
        let include_only =
            |args: &[String]| configured_codex_tool_policy(args).map(|policy| policy.include_only);
        assert_eq!(
            include_only(&args(&[
                "-c",
                "shell_environment_policy.include_only=[\"PATH\"]",
                "-c",
                "shell_environment_policy.exclude=[\"A\"]"
            ])),
            Some(vec!["PATH".to_string()])
        );
        assert_eq!(
            include_only(&args(&[
                "-c",
                "shell_environment_policy.include_only=[\"PATH\"]",
                "-c",
                "shell_environment_policy={inherit=\"core\"}"
            ])),
            Some(Vec::new())
        );
        assert_eq!(
            include_only(&args(&[
                "-c",
                "shell_environment_policy={include_only=[\"HOME\"]}"
            ])),
            Some(vec!["HOME".to_string()])
        );
        assert_eq!(configured_codex_tool_exclude(&[]), None);
        assert_eq!(
            configured_codex_tool_exclude(&args(&["-c", "model=\"o3\"", "--sandbox", "read-only"])),
            None
        );
        assert_eq!(
            configured_codex_tool_exclude(&args(&[
                "-c",
                "shell_environment_policy.exclude=[\"AWS_*\",\"GITHUB_TOKEN\"]"
            ])),
            Some(vec!["AWS_*".to_string(), "GITHUB_TOKEN".to_string()])
        );
        // A write of another key leaves no configured exclude, but the
        // launcher's policy is still written again.
        assert_eq!(
            configured_codex_tool_exclude(&args(&[
                "-c",
                "shell_environment_policy.inherit=\"core\""
            ])),
            Some(Vec::new())
        );
        // A later write replaces an earlier one; a whole table replaces all.
        assert_eq!(
            configured_codex_tool_exclude(&args(&[
                "-c",
                "shell_environment_policy.exclude=[\"A\"]",
                "--config",
                "shell_environment_policy.exclude=[\"B\"]"
            ])),
            Some(vec!["B".to_string()])
        );
        assert_eq!(
            configured_codex_tool_exclude(&args(&[
                "-c",
                "shell_environment_policy.exclude=[\"A\"]",
                "-c",
                "shell_environment_policy={inherit=\"all\"}"
            ])),
            Some(Vec::new())
        );
        assert_eq!(
            configured_codex_tool_exclude(&args(&[
                "-c",
                "shell_environment_policy={exclude=[\"C\"], include_only=[\"*\"]}"
            ])),
            Some(vec!["C".to_string()])
        );
        assert_eq!(
            configured_codex_tool_exclude(&args(&[
                "--config=shell_environment_policy.exclude=[\"X\"]",
                "-cshell_environment_policy.\"exclude\"=[\"Y\"]"
            ])),
            Some(vec!["Y".to_string()])
        );
        assert_eq!(
            configured_codex_tool_exclude(&args(&[
                "-c",
                "shell_environment_policy.exclude=not toml"
            ])),
            Some(Vec::new())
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
        // A library or module search path is refused even where an agent's
        // own list names it.
        for name in CODE_LOADING_PATH_ENV {
            assert!(!INHERITED_ENV_ALLOWLIST.contains(name), "{name}");
            assert!(!LAUNCH_ENV_ALLOWLIST.contains(name), "{name}");
            assert!(!inherited_env_allowed(name, &[]), "{name}");
            assert!(!inherited_env_allowed(name, &[name]), "{name}");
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
        for name in agent_inherited_env("codex")
            .into_iter()
            .chain(CODE_LOADING_PATH_ENV.iter().copied())
        {
            assert!(!include_only.iter().any(|p| p == name), "{name}");
        }
        let private = "AH_CODEX_OPENAI_ACCESS_TOKEN";
        let [flag, policy, exclude_flag, exclude] =
            codex_tool_env_policy_args(&[private], &ConfiguredToolPolicy::default());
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
