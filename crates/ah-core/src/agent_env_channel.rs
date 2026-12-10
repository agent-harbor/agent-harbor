// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The agent environment channel: how a launch hands the agent it starts the
//! task's environment variables
//! ([`crate::task_manager::TaskLaunchParams::environment_variables`]) with no
//! value on any command line.
//!
//! # Why not the command line
//!
//! Any local user can read the command line of every process
//! (`/proc/<pid>/cmdline`, `ps -ef`); only a process's owner can read its
//! environment (`/proc/<pid>/environ`). See proc(5):
//! <https://man7.org/linux/man-pages/man5/proc_pid_cmdline.5.html> and
//! <https://man7.org/linux/man-pages/man5/proc_pid_environ.5.html>. A task's
//! variables can be credentials (an API key, a proxy URL with a password).
//! They used to be appended to the launch as one `--agent-flags KEY=VALUE`
//! per variable, which put every value on the argv of the pane's shell
//! (`$SHELL -c '<command>'`), of `ah agent record` and of the agent launcher.
//!
//! # Why one variable, not the variables themselves
//!
//! The variables are the *agent's*: the launcher applies them to the agent it
//! starts (`AgentLaunchConfig::env` in `ah-agents`), and nothing between the
//! launching side and the launcher is meant to run with them. Exported as
//! themselves, they would also configure the pane's shell, `ah agent record`
//! and the launcher (a task's `LD_PRELOAD`, `HOME` or `PATH` changes what
//! those programs do), and a sandboxed agent would not get them at all: the
//! Linux sandbox passes on only an allow-list of what its launcher inherited.
//! So they travel together, encoded, in the one variable [`AGENT_ENV_VAR`],
//! which nothing but the launcher reads.
//!
//! # Wire format, version 1
//!
//! * **The channel.** [`AGENT_ENV_VAR`], in the launched command's own
//!   environment, holds one JSON object (RFC 8259,
//!   <https://www.rfc-editor.org/rfc/rfc8259>),
//!   `{"v":1,"session":"<session id>","vars":[["NAME","VALUE"],…]}`: the
//!   session the launch starts, and each variable once, in the order the task
//!   first gave it, with the last value the task gave it ([`AgentEnv::new`]),
//!   at most [`MAX_CHANNEL_BYTES`] long. The launching side puts it there
//!   ([`AgentEnv::channel_entry`]): a multiplexer pane gets it with the rest
//!   of [`crate::task_manager::PreparedSession::env`], which `ah-mux` carries
//!   to the pane in a launcher script only its owner can read (mode 0600, in
//!   a fresh mode-0700 directory, removed as the pane starts:
//!   `crates/ah-mux/src/pane_env.rs`); a launch spawned directly gets it in
//!   the child's environment. The programs in between (`$SHELL -c`,
//!   `ah agent record`) inherit it and do not read it.
//! * **The launch command** names the variables and the session, and only
//!   names them ([`AgentEnv::launch_args`]): [`AGENT_ENV_NAMES_FLAG`]
//!   `NAME,NAME,…` and [`AGENT_ENV_SESSION_FLAG`] `<session id>`. Each name
//!   is a portable shell variable name ([`is_portable_name`]), other than
//!   [`AGENT_ENV_VAR`] itself, so no name holds `,`, `=` or whitespace, and a
//!   token that holds `=` is a value on a command line, which the reader
//!   refuses. A session id is not a secret (`ah agent record --session-id`
//!   shows it too).
//! * **Reading.** The launcher reads the channel only when its command line
//!   names variables, with [`read_agent_env_from_channel`]: a launch that
//!   names none ignores an [`AGENT_ENV_VAR`] it inherited. The channel must
//!   be the one this launch was started with: the same session
//!   ([`AgentEnvChannelError::SessionMismatch`]) and exactly the variables
//!   named ([`AgentEnvChannelError::NamesMismatch`]). A pane's shell, and
//!   whatever it starts, inherits the channel its agent was started with, so
//!   a channel another launch left behind can be in the environment, naming
//!   the same variables; its session tells it apart. Any disagreement fails
//!   the read, rather than start the agent without its environment, or with
//!   another launch's. The launcher applies the variables to the agent at
//!   the place `--agent-flags KEY=VALUE` used to be applied, and keeps
//!   [`AGENT_ENV_VAR`] itself out of the agent's environment.
//!
//! Nothing in this module prints a value: errors and the `Debug` form of
//! [`AgentEnv`] name variables only.

use std::ffi::OsStr;

use serde::{Deserialize, Serialize};

/// The environment variable that carries a launch's agent environment (see
/// the module documentation). Not a secret itself, but it holds values that
/// are: it is set only in the environment, never on a command line. No task
/// variable may have this name ([`AgentEnvChannelError::ReservedName`]).
pub const AGENT_ENV_VAR: &str = "AH_AGENT_ENV";

/// The launch command's option that names the variables the channel carries,
/// as `NAME,NAME,…` (names only, never a value).
pub const AGENT_ENV_NAMES_FLAG: &str = "--agent-env-names";

/// The launch command's option that names the session the channel belongs
/// to, so the launcher never reads a channel another launch left behind.
pub const AGENT_ENV_SESSION_FLAG: &str = "--agent-env-session";

/// The option that used to carry `KEY=VALUE` pairs on the command line, and
/// that must not carry a value any more ([`check_agent_flags_carry_no_values`]).
pub const LEGACY_AGENT_FLAGS_FLAG: &str = "--agent-flags";

/// The version of the wire format this module writes and reads.
pub const WIRE_VERSION: u64 = 1;

/// The largest [`AGENT_ENV_VAR`] value written or read, in bytes. Larger than
/// any task's variables, and well under the 128 KiB Linux allows one
/// `NAME=VALUE` string of an environment (`MAX_ARG_STRLEN`, execve(2):
/// <https://man7.org/linux/man-pages/man2/execve.2.html>).
pub const MAX_CHANNEL_BYTES: usize = 64 * 1024;

/// The longest session id a channel is bound to, in bytes.
pub const MAX_SESSION_ID_BYTES: usize = 256;

/// How much of a token that is not a variable name an error quotes.
const QUOTED_TOKEN_CHARS: usize = 64;

/// Why a launch's agent environment cannot be written or read. No variant
/// holds or prints a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentEnvChannelError {
    /// A variable name is not a portable shell variable name.
    #[error(
        "agent environment variable name {name} is not a portable shell variable name \
         (letters, digits and '_', not starting with a digit)"
    )]
    NotAName {
        /// The offending name, quoted and shortened.
        name: String,
    },
    /// A variable is named [`AGENT_ENV_VAR`], the channel's own name.
    #[error("no agent environment variable may be named {AGENT_ENV_VAR}, which carries them all")]
    ReservedName,
    /// A value holds a NUL byte, which no environment can hold.
    #[error("the value of agent environment variable {name} contains a NUL byte")]
    NulInValue {
        /// The variable's name.
        name: String,
    },
    /// A command-line option carries a variable's value.
    #[error(
        "{flag} gives {name} a value on the command line, where any local user can read it; \
         a launch hands a variable's value to the agent in {AGENT_ENV_VAR} and names it \
         with {AGENT_ENV_NAMES_FLAG}"
    )]
    ValueOnCommandLine {
        /// The option that carried it.
        flag: &'static str,
        /// The variable's name, or a description when the token holds none.
        name: String,
    },
    /// The encoded variables are larger than [`MAX_CHANNEL_BYTES`].
    #[error(
        "the agent environment ({bytes} bytes encoded) is larger than the {limit}-byte \
         limit of {AGENT_ENV_VAR}"
    )]
    TooLarge {
        /// The encoded size.
        bytes: usize,
        /// [`MAX_CHANNEL_BYTES`].
        limit: usize,
    },
    /// A session id the channel cannot be bound to.
    #[error(
        "{session} is not a session id an agent environment can be bound to (1 to \
         {MAX_SESSION_ID_BYTES} bytes, no control characters)"
    )]
    NotASessionId {
        /// The offending id, quoted and shortened.
        session: String,
    },
    /// The command line names variables, and not their session.
    #[error(
        "the launch names agent environment variables ({names}) but not the session they \
         belong to ({AGENT_ENV_SESSION_FLAG})"
    )]
    SessionMissing {
        /// The names the command line gave.
        names: String,
    },
    /// The command line names variables, and the environment has no channel.
    #[error(
        "the launch names agent environment variables ({names}) but {AGENT_ENV_VAR} is \
         not set in its environment"
    )]
    ChannelMissing {
        /// The names the command line gave.
        names: String,
    },
    /// The channel is not UTF-8 text.
    #[error("{AGENT_ENV_VAR} is not UTF-8 text")]
    ChannelNotUnicode,
    /// The channel is not one JSON object.
    #[error("{AGENT_ENV_VAR} is not a JSON object")]
    NotAnObject,
    /// The channel is not a version-1 agent environment. Only the position
    /// is given: a parser's own message can quote the text, values included.
    #[error(
        "{AGENT_ENV_VAR} is not a version-{WIRE_VERSION} agent environment (malformed at \
         line {line}, column {column})"
    )]
    Malformed {
        /// 1-based line of the error.
        line: usize,
        /// 1-based column of the error.
        column: usize,
    },
    /// The channel is another version of the wire format.
    #[error(
        "{AGENT_ENV_VAR} holds agent environment version {version}; this Agent Harbor \
         reads version {WIRE_VERSION}"
    )]
    UnsupportedVersion {
        /// The version the channel declares.
        version: u64,
    },
    /// The channel belongs to another session: another launch left it in the
    /// environment this launch inherited.
    #[error(
        "{AGENT_ENV_VAR} carries the agent environment of session {channel}, not of this \
         launch's session {launch}"
    )]
    SessionMismatch {
        /// The session the command line names, quoted.
        launch: String,
        /// The session the channel is bound to, quoted.
        channel: String,
    },
    /// A name is given twice where each must be given once.
    #[error("agent environment variable {name} is given more than once")]
    DuplicateName {
        /// The repeated name.
        name: String,
    },
    /// The command line and the channel do not name the same variables.
    #[error(
        "the launch and {AGENT_ENV_VAR} disagree on the agent's environment: named but \
         not carried: [{missing}]; carried but not named: [{unexpected}]"
    )]
    NamesMismatch {
        /// Names on the command line that the channel does not carry.
        missing: String,
        /// Names the channel carries that the command line does not name.
        unexpected: String,
    },
}

/// Whether `name` is a portable shell variable name: letters, digits and
/// `_`, not starting with a digit (POSIX "Name",
/// <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap03.html#tag_03_216>).
/// `ah-mux`'s pane launcher accepts the same names (`validate_pane_env`).
pub fn is_portable_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first == '_' || first.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Whether `session` is a session id a channel can be bound to: 1 to
/// [`MAX_SESSION_ID_BYTES`] bytes, with no control character (so it is one
/// printable command-line argument, and one line in an error).
pub fn is_session_id(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= MAX_SESSION_ID_BYTES
        && !session.chars().any(char::is_control)
}

/// A token that is not a variable name, quoted and shortened for an error.
fn quoted_token(token: &str) -> String {
    let shortened: String = token.chars().take(QUOTED_TOKEN_CHARS).collect();
    if shortened.len() < token.len() {
        format!("{shortened:?}…")
    } else {
        format!("{shortened:?}")
    }
}

/// Check one variable name, as the writer and the reader both do.
fn check_name(name: &str) -> Result<(), AgentEnvChannelError> {
    if !is_portable_name(name) {
        return Err(AgentEnvChannelError::NotAName {
            name: quoted_token(name),
        });
    }
    if name == AGENT_ENV_VAR {
        return Err(AgentEnvChannelError::ReservedName);
    }
    Ok(())
}

/// Check one variable, as the writer and the reader both do.
fn check_var(name: &str, value: &str) -> Result<(), AgentEnvChannelError> {
    check_name(name)?;
    if value.contains('\0') {
        return Err(AgentEnvChannelError::NulInValue {
            name: name.to_string(),
        });
    }
    Ok(())
}

fn check_session(session: &str) -> Result<(), AgentEnvChannelError> {
    if is_session_id(session) {
        Ok(())
    } else {
        Err(AgentEnvChannelError::NotASessionId {
            session: quoted_token(session),
        })
    }
}

/// `token` holds `=`: name the variable it gives a value to, and never the
/// value. Before the `=` is a name, or the token is described instead.
fn value_on_command_line(flag: &'static str, token: &str) -> AgentEnvChannelError {
    let before = token.split_once('=').map_or(token, |(name, _)| name);
    AgentEnvChannelError::ValueOnCommandLine {
        flag,
        name: if is_portable_name(before) {
            before.to_string()
        } else {
            "a token that names no variable".to_string()
        },
    }
}

/// The JSON form of the channel, version 1.
#[derive(Serialize)]
struct WireV1Ref<'a> {
    v: u64,
    session: &'a str,
    vars: &'a [(String, String)],
}

/// The version every channel declares, read before the rest.
#[derive(Deserialize)]
struct WireVersion {
    v: u64,
}

/// The JSON form of the channel, version 1, as read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireV1 {
    #[allow(dead_code)] // Checked through `WireVersion` first.
    v: u64,
    session: String,
    vars: Vec<(String, String)>,
}

/// A launch's task variables, checked to travel on the channel: each name a
/// portable shell variable name, given once, with the last value the task
/// gave it, in the order the task first gave it, bound to the session the
/// launch starts.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AgentEnv {
    /// The session the channel is bound to; empty when there are no
    /// variables.
    session: String,
    vars: Vec<(String, String)>,
    /// The [`AGENT_ENV_VAR`] value, when there are variables.
    encoded: Option<String>,
}

impl std::fmt::Debug for AgentEnv {
    /// Names the session and the variables, and never shows a value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentEnv")
            .field("session", &self.session)
            .field(
                "names",
                &self.vars.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl AgentEnv {
    /// Check `vars` (a task's environment variables) and encode them for the
    /// launch of `session`.
    ///
    /// Fails, naming the variable and never its value, when a name is not a
    /// portable shell variable name ([`is_portable_name`]) or is
    /// [`AGENT_ENV_VAR`], when a value holds a NUL byte, when `session` is
    /// not a session id ([`is_session_id`]; checked only when there are
    /// variables) or when the encoded variables are larger than
    /// [`MAX_CHANNEL_BYTES`].
    pub fn new(session: &str, vars: &[(String, String)]) -> Result<Self, AgentEnvChannelError> {
        let mut unique: Vec<(String, String)> = Vec::with_capacity(vars.len());
        for (name, value) in vars {
            check_var(name, value)?;
            match unique.iter_mut().find(|(seen, _)| seen == name) {
                Some(entry) => entry.1.clone_from(value),
                None => unique.push((name.clone(), value.clone())),
            }
        }
        if unique.is_empty() {
            return Ok(Self::default());
        }
        check_session(session)?;
        let encoded = serde_json::to_string(&WireV1Ref {
            v: WIRE_VERSION,
            session,
            vars: &unique,
        })
        // A version, a string and a list of string pairs always serialize;
        // this is not reached.
        .map_err(|error| AgentEnvChannelError::Malformed {
            line: error.line(),
            column: error.column(),
        })?;
        if encoded.len() > MAX_CHANNEL_BYTES {
            return Err(AgentEnvChannelError::TooLarge {
                bytes: encoded.len(),
                limit: MAX_CHANNEL_BYTES,
            });
        }
        Ok(Self {
            session: session.to_string(),
            vars: unique,
            encoded: Some(encoded),
        })
    }

    /// Whether the task gave no variables (the launch then carries neither
    /// the channel nor [`Self::launch_args`]).
    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    /// The variables, each once, in order.
    pub fn vars(&self) -> &[(String, String)] {
        &self.vars
    }

    /// The [`AGENT_ENV_NAMES_FLAG`] value naming the variables, `NAME,NAME,…`,
    /// or `None` when there are none.
    pub fn names_arg(&self) -> Option<String> {
        (!self.vars.is_empty())
            .then(|| self.vars.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(","))
    }

    /// The [`AGENT_ENV_SESSION_FLAG`] value, the session the channel is bound
    /// to, or `None` when there are no variables.
    pub fn session_arg(&self) -> Option<&str> {
        (!self.vars.is_empty()).then_some(self.session.as_str())
    }

    /// The arguments the launch command carries for its launcher to read the
    /// channel back: [`AGENT_ENV_NAMES_FLAG`] `NAME,NAME,…`
    /// [`AGENT_ENV_SESSION_FLAG`] `<session id>`, or none when there are no
    /// variables. Names and the session only, never a value.
    pub fn launch_args(&self) -> Vec<String> {
        match (self.names_arg(), self.session_arg()) {
            (Some(names), Some(session)) => vec![
                AGENT_ENV_NAMES_FLAG.to_string(),
                names,
                AGENT_ENV_SESSION_FLAG.to_string(),
                session.to_string(),
            ],
            _ => Vec::new(),
        }
    }

    /// The environment entry, `(`[`AGENT_ENV_VAR`]`, <wire format>)`, that a
    /// launch command carrying [`Self::launch_args`] must be spawned with, or
    /// `None` when there are no variables.
    pub fn channel_entry(&self) -> Option<(String, String)> {
        self.encoded
            .as_ref()
            .map(|encoded| (AGENT_ENV_VAR.to_string(), encoded.clone()))
    }
}

/// The names an [`AGENT_ENV_NAMES_FLAG`] value gives, in order. The empty
/// value names nothing.
///
/// Fails on a token that holds `=` (a value on the command line), that is not
/// a portable shell variable name, that is [`AGENT_ENV_VAR`] or that repeats
/// a name.
pub fn parse_names_arg(names_arg: &str) -> Result<Vec<String>, AgentEnvChannelError> {
    if names_arg.is_empty() {
        return Ok(Vec::new());
    }
    let mut names: Vec<String> = Vec::new();
    for token in names_arg.split(',') {
        if token.contains('=') {
            return Err(value_on_command_line(AGENT_ENV_NAMES_FLAG, token));
        }
        check_name(token)?;
        if names.iter().any(|name| name == token) {
            return Err(AgentEnvChannelError::DuplicateName {
                name: token.to_string(),
            });
        }
        names.push(token.to_string());
    }
    Ok(names)
}

/// Decode an [`AGENT_ENV_VAR`] value: its session, and its variables, in
/// order, each checked as [`AgentEnv::new`] checks a task's. The value must
/// be one JSON object with exactly the version-1 members, each once, and
/// nothing after it.
fn decode_channel(text: &str) -> Result<(String, Vec<(String, String)>), AgentEnvChannelError> {
    if text.len() > MAX_CHANNEL_BYTES {
        return Err(AgentEnvChannelError::TooLarge {
            bytes: text.len(),
            limit: MAX_CHANNEL_BYTES,
        });
    }
    // A derived `Deserialize` also accepts a struct written as a JSON array
    // (`[1,"session",[…]]`); only the object form is the wire format. JSON
    // whitespace is space, tab, line feed and carriage return (RFC 8259 § 2).
    if !text.trim_start_matches([' ', '\t', '\n', '\r']).starts_with('{') {
        return Err(AgentEnvChannelError::NotAnObject);
    }
    let malformed = |error: serde_json::Error| AgentEnvChannelError::Malformed {
        line: error.line(),
        column: error.column(),
    };
    let version: WireVersion = serde_json::from_str(text).map_err(malformed)?;
    if version.v != WIRE_VERSION {
        return Err(AgentEnvChannelError::UnsupportedVersion { version: version.v });
    }
    // Refuses an unknown member, a repeated one and trailing text.
    let wire: WireV1 = serde_json::from_str(text).map_err(malformed)?;
    check_session(&wire.session)?;
    let mut checked: Vec<(String, String)> = Vec::with_capacity(wire.vars.len());
    for (name, value) in wire.vars {
        check_var(&name, &value)?;
        if checked.iter().any(|(seen, _)| *seen == name) {
            return Err(AgentEnvChannelError::DuplicateName { name });
        }
        checked.push((name, value));
    }
    Ok((wire.session, checked))
}

/// The receiver's read: the variables `names_arg` (an
/// [`AGENT_ENV_NAMES_FLAG`] value) names, from `channel` (the
/// [`AGENT_ENV_VAR`] value, when set), which must be bound to `session_arg`
/// (the [`AGENT_ENV_SESSION_FLAG`] value, when given), in the channel's
/// order.
///
/// No names is no variables, and the channel is then not read at all. Fails
/// when the names do not parse ([`parse_names_arg`]), or when names are given
/// and the session is not, or is not a session id, or the channel is not
/// set, is not UTF-8, is not a version-1 agent environment, belongs to
/// another session or does not carry exactly the variables named.
pub fn read_agent_env(
    names_arg: &str,
    session_arg: Option<&str>,
    channel: Option<&OsStr>,
) -> Result<Vec<(String, String)>, AgentEnvChannelError> {
    let names = parse_names_arg(names_arg)?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let Some(session) = session_arg else {
        return Err(AgentEnvChannelError::SessionMissing {
            names: names.join(","),
        });
    };
    check_session(session)?;
    let Some(channel) = channel else {
        return Err(AgentEnvChannelError::ChannelMissing {
            names: names.join(","),
        });
    };
    let text = channel.to_str().ok_or(AgentEnvChannelError::ChannelNotUnicode)?;
    let (channel_session, vars) = decode_channel(text)?;
    if channel_session != session {
        return Err(AgentEnvChannelError::SessionMismatch {
            launch: quoted_token(session),
            channel: quoted_token(&channel_session),
        });
    }
    let missing: Vec<&str> = names
        .iter()
        .filter(|name| !vars.iter().any(|(carried, _)| carried == *name))
        .map(String::as_str)
        .collect();
    let unexpected: Vec<&str> = vars
        .iter()
        .filter(|(carried, _)| !names.iter().any(|name| name == carried))
        .map(|(carried, _)| carried.as_str())
        .collect();
    if !missing.is_empty() || !unexpected.is_empty() {
        return Err(AgentEnvChannelError::NamesMismatch {
            missing: missing.join(","),
            unexpected: unexpected.join(","),
        });
    }
    Ok(vars)
}

/// What `ah agent start` (and every launcher that builds its arguments)
/// calls with its [`AGENT_ENV_NAMES_FLAG`] and [`AGENT_ENV_SESSION_FLAG`]
/// values: the task's variables, from this process's [`AGENT_ENV_VAR`], to
/// apply to the agent ([`read_agent_env`] says when it fails). It reads the
/// environment and changes nothing in it; the caller removes
/// [`AGENT_ENV_VAR`] from the environment it passes on.
pub fn read_agent_env_from_channel(
    names_arg: &str,
    session_arg: Option<&str>,
) -> Result<Vec<(String, String)>, AgentEnvChannelError> {
    read_agent_env(
        names_arg,
        session_arg,
        std::env::var_os(AGENT_ENV_VAR).as_deref(),
    )
}

/// Refuse an `--agent-flags` value that gives a variable a value: a token
/// (whitespace-separated, as `ah agent start` splits it) that holds `=` and
/// is not a flag (does not start with `-`). `ah agent start` applied every
/// `KEY=VALUE` token to the agent's environment, so such a token is a value
/// on the command line, where any local user can read it. Flags pass, flags
/// with a value (`--tui-testing-uri=tcp://…`) included.
pub fn check_agent_flags_carry_no_values(agent_flags: &str) -> Result<(), AgentEnvChannelError> {
    let assignment = agent_flags
        .split_whitespace()
        .find(|token| token.contains('=') && !token.starts_with('-'));
    match assignment {
        Some(token) => Err(value_on_command_line(LEGACY_AGENT_FLAGS_FLAG, token)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    /// A value no test may find in an error, a `Debug` form or a names list.
    const SECRET: &str = "sk-agent-env-channel-secret-value";

    /// The session the tests bind their channels to.
    const SESSION: &str = "01JAGENTENVCHANNELSESSION";

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
    }

    /// Values a shell, a JSON encoder or a whitespace split would mangle.
    fn awkward_vars() -> Vec<(String, String)> {
        vec![
            pair("AH_PLAIN", "plain"),
            pair("OPENAI_API_KEY", SECRET),
            pair("SPACED", "two words = and an equals sign"),
            pair("QUOTED", "it's \"quoted\" \\ $(touch never) `x` ${HOME}"),
            pair("MULTILINE", "line one\nline two\r\n\ttabbed"),
            pair("UNICODE", "λ ünïcödé 🦀 \u{1f}"),
            pair("EMPTY", ""),
            pair("_LEADING_UNDERSCORE", "ok"),
        ]
    }

    fn channel_of(env: &AgentEnv) -> OsString {
        let (name, value) = env.channel_entry().expect("a channel entry");
        assert_eq!(name, AGENT_ENV_VAR);
        OsString::from(value)
    }

    /// Read `text` as the channel of a launch of [`SESSION`] naming `names`.
    fn read_text(names: &str, text: &str) -> Result<Vec<(String, String)>, AgentEnvChannelError> {
        read_agent_env(names, Some(SESSION), Some(OsStr::new(text)))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_channel_round_trips_every_value_byte_for_byte() {
        let vars = awkward_vars();
        let env = AgentEnv::new(SESSION, &vars).expect("valid variables");
        let names = env.names_arg().expect("names");
        let read =
            read_agent_env(&names, env.session_arg(), Some(&channel_of(&env))).expect("read back");
        assert_eq!(read, vars);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_launch_args_hold_names_and_session_and_never_a_value() {
        let vars = awkward_vars();
        let env = AgentEnv::new(SESSION, &vars).expect("valid variables");
        let names =
            "AH_PLAIN,OPENAI_API_KEY,SPACED,QUOTED,MULTILINE,UNICODE,EMPTY,_LEADING_UNDERSCORE";
        assert_eq!(env.names_arg().as_deref(), Some(names));
        assert_eq!(env.session_arg(), Some(SESSION));
        let args = env.launch_args();
        assert_eq!(
            args,
            [AGENT_ENV_NAMES_FLAG, names, AGENT_ENV_SESSION_FLAG, SESSION]
        );
        for (_, value) in vars.iter().filter(|(_, value)| !value.is_empty()) {
            assert!(
                !args.iter().any(|arg| arg.contains(value.as_str())),
                "a value in the launch arguments"
            );
        }
        assert!(
            !args.iter().any(|arg| arg.contains('=')),
            "no launch argument holds '='"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_repeated_name_keeps_its_first_place_and_last_value() {
        let env = AgentEnv::new(SESSION, &[pair("A", "1"), pair("B", "2"), pair("A", "3")])
            .expect("valid");
        assert_eq!(env.vars(), &[pair("A", "3"), pair("B", "2")]);
        assert_eq!(env.names_arg().as_deref(), Some("A,B"));
    }

    /// No variables, no channel and no launch arguments, whatever the
    /// session id: a launch without variables is not changed by it.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_no_variables_carry_no_channel_and_no_names() {
        for session in [SESSION, "", "bad\nid"] {
            let env = AgentEnv::new(session, &[]).expect("valid");
            assert!(env.is_empty());
            assert_eq!(env.names_arg(), None);
            assert_eq!(env.session_arg(), None);
            assert!(env.launch_args().is_empty());
            assert_eq!(env.channel_entry(), None);
        }
        assert_eq!(read_agent_env("", None, None), Ok(Vec::new()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_writer_refuses_what_cannot_travel_without_showing_the_value() {
        for name in ["", "1ABC", "A-B", "A.B", "A B", "A=B", "A,B", "ÄB"] {
            let error = AgentEnv::new(SESSION, &[pair(name, SECRET)]).expect_err(name);
            assert!(
                matches!(error, AgentEnvChannelError::NotAName { .. }),
                "{name:?}: {error:?}"
            );
            assert!(!error.to_string().contains(SECRET), "{error}");
        }
        assert_eq!(
            AgentEnv::new(SESSION, &[pair(AGENT_ENV_VAR, SECRET)]),
            Err(AgentEnvChannelError::ReservedName)
        );
        let error =
            AgentEnv::new(SESSION, &[pair("NUL", &format!("{SECRET}\0tail"))]).expect_err("NUL");
        assert_eq!(
            error,
            AgentEnvChannelError::NulInValue {
                name: "NUL".to_string()
            }
        );
        assert!(!error.to_string().contains(SECRET), "{error}");
        let error = AgentEnv::new(SESSION, &[pair("BIG", &"x".repeat(MAX_CHANNEL_BYTES))])
            .expect_err("too large");
        assert!(
            matches!(error, AgentEnvChannelError::TooLarge { .. }),
            "{error:?}"
        );
        let too_long = "s".repeat(MAX_SESSION_ID_BYTES + 1);
        for session in ["", "two\nlines", "tab\there", too_long.as_str()] {
            let error = AgentEnv::new(session, &[pair("A", SECRET)]).expect_err(session);
            assert!(
                matches!(error, AgentEnvChannelError::NotASessionId { .. }),
                "{session:?}: {error:?}"
            );
            assert!(!error.to_string().contains(SECRET), "{error}");
        }
        assert!(AgentEnv::new(&"s".repeat(MAX_SESSION_ID_BYTES), &[pair("A", "1")]).is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_debug_form_names_variables_only() {
        let env = AgentEnv::new(SESSION, &awkward_vars()).expect("valid");
        let shown = format!("{env:?}");
        assert!(shown.contains("OPENAI_API_KEY"), "{shown}");
        assert!(shown.contains(SESSION), "{shown}");
        assert!(!shown.contains(SECRET), "{shown}");
        assert!(!shown.contains("two words"), "{shown}");
    }

    /// A value on the command line is refused, and the error names the
    /// variable without repeating its value.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_names_arg_refuses_a_value() {
        let error = read_agent_env(&format!("A,OPENAI_API_KEY={SECRET}"), Some(SESSION), None)
            .expect_err("a value in the names list");
        assert_eq!(
            error,
            AgentEnvChannelError::ValueOnCommandLine {
                flag: AGENT_ENV_NAMES_FLAG,
                name: "OPENAI_API_KEY".to_string(),
            }
        );
        assert!(!error.to_string().contains(SECRET), "{error}");
        let error = parse_names_arg(&format!("not a name={SECRET}")).expect_err("odd token");
        assert!(
            matches!(&error, AgentEnvChannelError::ValueOnCommandLine { name, .. }
                if name == "a token that names no variable"),
            "{error:?}"
        );
        assert!(!error.to_string().contains(SECRET), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_names_arg_refuses_malformed_lists() {
        for names in ["A,", ",A", "A,,B", "A B", "1A", "A,A", "A,AH_AGENT_ENV"] {
            assert!(parse_names_arg(names).is_err(), "{names:?} must be refused");
        }
        assert_eq!(
            parse_names_arg("A,A"),
            Err(AgentEnvChannelError::DuplicateName {
                name: "A".to_string()
            })
        );
        assert_eq!(
            parse_names_arg(AGENT_ENV_VAR),
            Err(AgentEnvChannelError::ReservedName)
        );
        let long = "-".repeat(500);
        let error = parse_names_arg(&long).expect_err("not a name");
        assert!(
            error.to_string().len() < 300,
            "a long token is shortened: {error}"
        );
    }

    /// Names with no session or no channel fail closed: the agent does not
    /// start without the environment its launch named.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_named_variables_without_a_channel_fail_closed() {
        let env = AgentEnv::new(SESSION, &[pair("A", SECRET), pair("B", "2")]).expect("valid");
        assert_eq!(
            read_agent_env("A,B", Some(SESSION), None),
            Err(AgentEnvChannelError::ChannelMissing {
                names: "A,B".to_string()
            })
        );
        assert_eq!(
            read_agent_env("A,B", None, Some(&channel_of(&env))),
            Err(AgentEnvChannelError::SessionMissing {
                names: "A,B".to_string()
            })
        );
        assert!(matches!(
            read_agent_env("A,B", Some("bad\nid"), Some(&channel_of(&env))),
            Err(AgentEnvChannelError::NotASessionId { .. })
        ));
    }

    /// A channel bound to another session is refused, even one that names
    /// the very variables this launch names: a pane's shell inherits the
    /// channel its agent was started with, and a later launch must never
    /// take it for its own.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_channel_of_another_session_is_never_read() {
        let stale =
            AgentEnv::new("01JOTHERLAUNCH", &[pair("A", SECRET), pair("B", "2")]).expect("valid");
        let error = read_agent_env("A,B", Some(SESSION), Some(&channel_of(&stale)))
            .expect_err("another session's channel");
        assert_eq!(
            error,
            AgentEnvChannelError::SessionMismatch {
                launch: format!("{SESSION:?}"),
                channel: "\"01JOTHERLAUNCH\"".to_string(),
            }
        );
        assert!(!error.to_string().contains(SECRET), "{error}");
        // A channel bound to no usable session is no channel of this one's.
        assert!(matches!(
            read_text("A", r#"{"v":1,"session":"","vars":[["A","1"]]}"#),
            Err(AgentEnvChannelError::NotASessionId { .. })
        ));
    }

    /// The names must be exactly the channel's, both ways.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_names_and_channel_must_agree() {
        let env = AgentEnv::new(SESSION, &[pair("A", "1"), pair("B", SECRET)]).expect("valid");
        let channel = channel_of(&env);
        assert_eq!(
            read_agent_env("A", Some(SESSION), Some(&channel)),
            Err(AgentEnvChannelError::NamesMismatch {
                missing: String::new(),
                unexpected: "B".to_string()
            })
        );
        assert_eq!(
            read_agent_env("A,B,C", Some(SESSION), Some(&channel)),
            Err(AgentEnvChannelError::NamesMismatch {
                missing: "C".to_string(),
                unexpected: String::new()
            })
        );
        // Order of the names does not matter; the channel's order is kept.
        assert_eq!(
            read_agent_env("B,A", Some(SESSION), Some(&channel)),
            Ok(vec![pair("A", "1"), pair("B", SECRET)])
        );
    }

    /// A launch that names no variable does not read the channel, so an
    /// [`AGENT_ENV_VAR`] it inherited (from the pane that started it, say),
    /// well-formed or not, is neither applied nor an error.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_launch_naming_nothing_ignores_an_inherited_channel() {
        let env = AgentEnv::new(SESSION, &[pair("A", SECRET)]).expect("valid");
        assert_eq!(
            read_agent_env("", Some(SESSION), Some(&channel_of(&env))),
            Ok(Vec::new())
        );
        assert_eq!(
            read_agent_env("", None, Some(OsStr::new("not json"))),
            Ok(Vec::new())
        );
    }

    /// The wire format is pinned: a reader of another build reads this
    /// text, and a channel this reader cannot vouch for is refused without
    /// quoting it.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_channel_wire_format_is_version_1_json() {
        let env = AgentEnv::new("s-1", &[pair("A", "x\"y"), pair("B", "")]).expect("valid");
        let (_, text) = env.channel_entry().expect("entry");
        assert_eq!(
            text,
            r#"{"v":1,"session":"s-1","vars":[["A","x\"y"],["B",""]]}"#
        );
        assert_eq!(
            read_agent_env("A,B", Some("s-1"), Some(OsStr::new(&text))),
            Ok(vec![pair("A", "x\"y"), pair("B", "")])
        );

        let refused = |text: &str| read_text("A", text).expect_err("refused channel");
        let error = refused(&format!(
            r#"{{"v":1,"session":"{SESSION}","vars":[["A",{SECRET}]]}}"#
        ));
        assert!(
            matches!(error, AgentEnvChannelError::Malformed { .. }),
            "{error:?}"
        );
        assert!(!error.to_string().contains(SECRET), "{error}");
        assert_eq!(
            refused(&format!(
                r#"{{"v":2,"session":"{SESSION}","vars":[["A","1"]]}}"#
            )),
            AgentEnvChannelError::UnsupportedVersion { version: 2 }
        );
        assert_eq!(
            refused(&format!(
                r#"{{"v":1,"session":"{SESSION}","vars":[["A","1"],["A","2"]]}}"#
            )),
            AgentEnvChannelError::DuplicateName {
                name: "A".to_string()
            }
        );
        assert!(matches!(
            refused(&format!(
                r#"{{"v":1,"session":"{SESSION}","vars":[["A-B","1"]]}}"#
            )),
            AgentEnvChannelError::NotAName { .. }
        ));
        assert_eq!(
            refused(&format!(
                r#"{{"v":1,"session":"{SESSION}","vars":[["AH_AGENT_ENV","1"]]}}"#
            )),
            AgentEnvChannelError::ReservedName
        );
        assert_eq!(
            refused(&format!(
                r#"{{"v":1,"session":"{SESSION}","vars":[["A","1\u0000"]]}}"#
            )),
            AgentEnvChannelError::NulInValue {
                name: "A".to_string()
            }
        );
        assert!(matches!(
            refused(&" ".repeat(MAX_CHANNEL_BYTES + 1)),
            AgentEnvChannelError::TooLarge { .. }
        ));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                read_agent_env(
                    "A",
                    Some(SESSION),
                    Some(OsStr::from_bytes(b"{\"v\":1,\xff}"))
                ),
                Err(AgentEnvChannelError::ChannelNotUnicode)
            );
        }
    }

    /// Only one JSON object with exactly the version-1 members, each once,
    /// and nothing after it, is a channel: a looser reader could be steered
    /// to read variables the writer never wrote.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_channel_must_be_one_strict_json_object() {
        let good = format!(r#"{{"v":1,"session":"{SESSION}","vars":[["A","1"]]}}"#);
        assert_eq!(read_text("A", &good), Ok(vec![pair("A", "1")]));
        assert_eq!(
            read_text("A", &format!(" \n\t{good}\r\n")),
            Ok(vec![pair("A", "1")]),
            "JSON whitespace around the object is allowed"
        );
        for not_an_object in [
            format!(r#"[1,"{SESSION}",[["A","1"]]]"#),
            "1".to_string(),
            r#""text""#.to_string(),
            String::new(),
            format!("\u{a0}{good}"),
        ] {
            assert_eq!(
                read_text("A", &not_an_object),
                Err(AgentEnvChannelError::NotAnObject),
                "{not_an_object:?}"
            );
        }
        for malformed in [
            // An unknown member.
            format!(r#"{{"v":1,"session":"{SESSION}","vars":[["A","1"]],"extra":true}}"#),
            // A member given twice.
            format!(r#"{{"v":1,"v":1,"session":"{SESSION}","vars":[["A","1"]]}}"#),
            format!(r#"{{"v":1,"session":"{SESSION}","vars":[],"vars":[["A","1"]]}}"#),
            format!(r#"{{"v":1,"session":"x","session":"{SESSION}","vars":[["A","1"]]}}"#),
            // A member missing.
            r#"{"v":1,"vars":[["A","1"]]}"#.to_string(),
            format!(r#"{{"v":1,"session":"{SESSION}"}}"#),
            r#"{"session":"s","vars":[["A","1"]]}"#.to_string(),
            // Text after the object.
            format!("{good}{good}"),
            format!("{good} x"),
            // A variable that is not a pair of strings.
            format!(r#"{{"v":1,"session":"{SESSION}","vars":[["A"]]}}"#),
            format!(r#"{{"v":1,"session":"{SESSION}","vars":[["A","1","2"]]}}"#),
            format!(r#"{{"v":1,"session":"{SESSION}","vars":[{{"A":"1"}}]}}"#),
            format!(r#"{{"v":1,"session":"{SESSION}","vars":[["A",1]]}}"#),
            format!(r#"{{"v":1,"session":"{SESSION}","vars":{{"A":"1"}}}}"#),
            // A version or a session of the wrong type.
            format!(r#"{{"v":"1","session":"{SESSION}","vars":[["A","1"]]}}"#),
            r#"{"v":1,"session":7,"vars":[["A","1"]]}"#.to_string(),
        ] {
            assert!(
                matches!(
                    read_text("A", &malformed),
                    Err(AgentEnvChannelError::Malformed { .. })
                ),
                "{malformed:?}: {:?}",
                read_text("A", &malformed)
            );
        }
    }

    /// The legacy option may still carry flags, flags with a value included;
    /// a variable's value on it is refused, naming the variable only.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_legacy_option_refuses_values() {
        for flags in [
            "",
            "--scenario basic NAME_ONLY",
            "--tui-testing-uri=tcp://127.0.0.1:5555 --x=y -c",
        ] {
            assert_eq!(
                check_agent_flags_carry_no_values(flags),
                Ok(()),
                "{flags:?}"
            );
        }
        // Every token `ah agent start` would have applied as `KEY=VALUE`,
        // portable name or not.
        for flags in ["-c key=value", "=x", "1A=x", "MY-KEY=x", "EMPTY="] {
            let error = check_agent_flags_carry_no_values(flags).expect_err(flags);
            assert!(
                matches!(error, AgentEnvChannelError::ValueOnCommandLine { .. }),
                "{flags:?}: {error:?}"
            );
        }
        let error = check_agent_flags_carry_no_values(&format!("--x=y A OPENAI_API_KEY={SECRET}"))
            .expect_err("a value");
        assert_eq!(
            error,
            AgentEnvChannelError::ValueOnCommandLine {
                flag: LEGACY_AGENT_FLAGS_FLAG,
                name: "OPENAI_API_KEY".to_string(),
            }
        );
        assert!(!error.to_string().contains(SECRET), "{error}");
        let error =
            check_agent_flags_carry_no_values(&format!("MY-KEY={SECRET}")).expect_err("a value");
        assert!(!error.to_string().contains(SECRET), "{error}");
    }

    /// The read of this process's own environment is the same read.
    #[test]
    #[serial_test::serial(env)]
    fn agent_flags_reader_reads_this_processs_channel() {
        let _restore = crate::test_env::EnvRestore::capture(&[AGENT_ENV_VAR]);
        let env = AgentEnv::new(SESSION, &[pair("A", SECRET)]).expect("valid");
        let (name, value) = env.channel_entry().expect("entry");
        // Serialized against every other test that touches the environment
        // (`serial(env)`), and restored on drop.
        std::env::set_var(&name, &value);
        assert_eq!(
            read_agent_env_from_channel("A", Some(SESSION)),
            Ok(vec![pair("A", SECRET)])
        );
        assert!(matches!(
            read_agent_env_from_channel("A", Some("01JANOTHERSESSION")),
            Err(AgentEnvChannelError::SessionMismatch { .. })
        ));
        std::env::remove_var(&name);
        assert!(matches!(
            read_agent_env_from_channel("A", Some(SESSION)),
            Err(AgentEnvChannelError::ChannelMissing { .. })
        ));
        assert_eq!(read_agent_env_from_channel("", None), Ok(Vec::new()));
    }
}
