// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spawn-time contract between the command-trace shim and
//! `ah-command-relay`, the per-command interposer of the `auto_background`
//! takeover transport (`specs/Agent-Anti-Halting.md` § "Interactive Process
//! Background Management" → "Implementation"; Agent Notification Channel M11
//! phase 2b).
//!
//! A recorder whose session can take a hung foreground command over sets two
//! variables in the agent's environment: [`TAKEOVER_SOCKET_ENV`] (the
//! recorder's takeover socket) and [`RELAY_PATH_ENV`] (the relay binary).
//! The shim, loaded in the agent, then rewrites the spawn of every **command**
//! the agent starts ([`interposes_on`]: the live monitor's own selection,
//! [`crate::command_selection`]) into
//!
//! ```text
//! <relay> --exec <program path> -- <argv[0]> <argv[1]> …
//! ```
//!
//! ([`relay_argv`]), keeping the environment. The relay strips both variables
//! before it runs the real command, so nothing **inside** a command is ever
//! interposed on again. That is the only exclusion by position: the shim is
//! loaded throughout the agent's process tree, so a command-shaped spawn made
//! anywhere in it that is not already inside a command is interposed on too —
//! a shell an MCP server or another helper the agent started runs is a
//! command the agent waits on just as the agent's own are, and the live
//! monitor treats it the same way. Without both variables nothing is
//! rewritten — `monitor` delivery, a session without a live monitor, an agent
//! whose harness the transport was not verified against, an agent without the
//! shim.

use crate::command_selection::{agent_internal_shell, invokes_shell_command, is_package_script};

/// The recorder's takeover socket (a Unix-domain socket path). Set by the
/// recorder in the agent's environment; its presence, with
/// [`RELAY_PATH_ENV`], is what makes the shim interpose.
pub const TAKEOVER_SOCKET_ENV: &str = "AH_ANTI_HALT_TAKEOVER";

/// The `ah-command-relay` binary the shim rewrites a command's spawn to run.
pub const RELAY_PATH_ENV: &str = "AH_COMMAND_RELAY";

/// The variables that select interposition, which the relay removes from the
/// real command's environment (and its own) so the command's own descendants
/// are never interposed on.
pub const RELAY_SELECTION_ENV: [&str; 2] = [TAKEOVER_SOCKET_ENV, RELAY_PATH_ENV];

/// Set in the environment of a command the relay runs in its own place
/// (`execve` in the same process, because it could not take the command over).
/// After the `execve` the process shows the command's argv, so this is what
/// tells a process listing that the command is one the agent waits on
/// (`/proc/<pid>/environ` keeps the exec-time environment). The command's own
/// descendants inherit it, which the "outermost" rule of the activity record's
/// tool executions already excludes.
pub const IN_PLACE_ENV: &str = "AH_COMMAND_RELAY_IN_PLACE";

/// The relay binary's file name (without a platform suffix).
pub const RELAY_BINARY_NAME: &str = "ah-command-relay";

/// Diagnostics the **relay** must not emit, because its standard error is the
/// command's: the command-trace shim is loaded into the relay too (it has to
/// be — the shim's `exec` hook in the keeper's child is what reports the
/// command's start to the monitor), and a shim writes its diagnostics to the
/// standard error of whatever process it is loaded in. With these switched on
/// in the agent's environment, every command's output would carry the shim's
/// chatter.
///
/// The shim therefore sets each of them to `0` in the relay's environment and
/// saves the agent's value under [`SAVED_PREFIX`]; the relay restores the
/// agent's value for the command, so the command's own processes log exactly
/// as the operator asked.
pub const QUIET_IN_RELAY: [&str; 2] = ["AH_CMDTRACE_LOG", "STACKABLE_HOOKS_LOG"];

/// What a saved [`QUIET_IN_RELAY`] value is named in the relay's environment.
pub const SAVED_PREFIX: &str = "AH_COMMAND_RELAY_SAVED_";

/// `env` (`KEY=VALUE` entries) with [`QUIET_IN_RELAY`] silenced for the relay
/// and each original value saved for it to restore.
#[must_use]
pub fn quiet_relay_env(env: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::with_capacity(env.len() + QUIET_IN_RELAY.len() * 2);
    let mut saved: Vec<Vec<u8>> = Vec::new();
    for entry in env {
        let silenced = QUIET_IN_RELAY.iter().find(|name| {
            entry
                .strip_prefix(name.as_bytes())
                .is_some_and(|rest| rest.first() == Some(&b'='))
        });
        match silenced {
            Some(name) => {
                let value = &entry[name.len() + 1..];
                let mut save = format!("{SAVED_PREFIX}{name}=").into_bytes();
                save.extend_from_slice(value);
                saved.push(save);
            }
            None => {
                // A stale saved entry from an outer relay must not survive.
                if !entry.starts_with(SAVED_PREFIX.as_bytes()) {
                    out.push(entry.clone());
                }
            }
        }
    }
    out.extend(saved);
    for name in QUIET_IN_RELAY {
        out.push(format!("{name}=0").into_bytes());
    }
    out
}

/// The option naming the real program's path in the relay's argument vector.
pub const EXEC_OPTION: &str = "--exec";

/// The separator after which the relay's argument vector holds the real
/// command's own, `argv[0]` included.
pub const ARGV_SEPARATOR: &str = "--";

/// The relay's argument vector for running `program` (the path the original
/// spawn would have executed, after any `PATH` search) with the argument
/// vector `argv` (its `argv[0]` kept as the caller set it).
#[must_use]
pub fn relay_argv(relay: &[u8], program: &[u8], argv: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut words = Vec::with_capacity(argv.len() + 4);
    words.push(relay.to_vec());
    words.push(EXEC_OPTION.as_bytes().to_vec());
    words.push(program.to_vec());
    words.push(ARGV_SEPARATOR.as_bytes().to_vec());
    words.extend(argv.iter().cloned());
    words
}

/// The real command a relay's argument vector (`args`, `argv[0]` included)
/// names: the program's path and its own argument vector. `None` when `args`
/// is not a relay invocation of the [`relay_argv`] shape (no program, no
/// separator, or an empty command argument vector).
#[must_use]
pub fn parse_relay_argv<S: AsRef<[u8]>>(args: &[S]) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut rest = args.iter().skip(1);
    if rest.next()?.as_ref() != EXEC_OPTION.as_bytes() {
        return None;
    }
    let program = rest.next()?.as_ref().to_vec();
    if program.is_empty() || rest.next()?.as_ref() != ARGV_SEPARATOR.as_bytes() {
        return None;
    }
    let argv: Vec<Vec<u8>> = rest.map(|arg| arg.as_ref().to_vec()).collect();
    if argv.is_empty() {
        return None;
    }
    Some((program, argv))
}

/// The argument the command supervisor is re-executed with: the recorder runs
/// its launch through `ah __ah-supervise-command-tree <command…>`, and the
/// monitor takes everything behind that process as launch plumbing, not as the
/// agent's commands. `ah_proc_contain::command_supervisor::ARGUMENT` is the
/// same string (an `ah-agents` test asserts it).
pub const COMMAND_SUPERVISOR_ARGUMENT: &str = "__ah-supervise-command-tree";

/// Whether an argument vector is the command supervisor's re-execution
/// ([`COMMAND_SUPERVISOR_ARGUMENT`]). Such a spawn is Agent Harbor's own
/// plumbing: interposing on it makes the relay execute `/proc/self/exe`, which
/// resolves to the relay itself, and the supervisor never starts.
#[must_use]
pub fn is_command_supervisor(args: &[String]) -> bool {
    args.iter().any(|arg| arg == COMMAND_SUPERVISOR_ARGUMENT)
}

/// Whether a process is the relay, by its executable or `argv[0]` file name.
///
/// The relay is Agent Harbor's launch plumbing between the agent and a
/// command: the live monitor never takes it for a command (its argument
/// vector does name a command-string shell, after the separator) and judges
/// the shell it starts instead.
#[must_use]
pub fn is_command_relay(executable: &str, args: &[String]) -> bool {
    let named = |word: &str| {
        let file = word.rsplit(['/', '\\']).next().unwrap_or_default();
        let file = file.strip_suffix(".exe").unwrap_or(file);
        file == RELAY_BINARY_NAME
    };
    named(executable) || args.first().is_some_and(|arg0| named(arg0))
}

/// Whether the spawn of `program` with `argv` and `env` (`KEY=VALUE`
/// entries), by the process `spawner` (the process that will be the new
/// process's parent), is one the takeover transport interposes on: a
/// **command** in the live monitor's sense — a shell invoked on a command
/// string that is not one of the agent's internal shells nor a package
/// runner's script — and not an Agent Harbor launch wrapper (a process the
/// launcher marked, [`crate::is_launched_agent`]) nor the relay itself.
///
/// What the shim cannot see at spawn time — whether the agent waits on the
/// command in the foreground, or a `Monitor`-tool command reads its output —
/// the relay decides from its own descriptors, and the live monitor at the
/// conclusion; both leave a command they do not take over running exactly as
/// it would without the relay.
#[must_use]
pub fn interposes_on(program: &[u8], argv: &[Vec<u8>], env: &[Vec<u8>], spawner: u32) -> bool {
    let program = String::from_utf8_lossy(program);
    let args: Vec<String> =
        argv.iter().map(|arg| String::from_utf8_lossy(arg).into_owned()).collect();
    invokes_shell_command(&program, &args)
        && !is_command_relay(&program, &args)
        && !is_command_supervisor(&args)
        && !crate::is_launched_agent(env, spawner)
        && agent_internal_shell(argv, env).is_none()
        && !is_package_script(argv, env)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(items: &[&str]) -> Vec<Vec<u8>> {
        items.iter().map(|item| item.as_bytes().to_vec()).collect()
    }

    /// The relay's argument vector round-trips the real command's path and
    /// argument vector, `argv[0]` and arguments that look like the relay's own
    /// options included; anything else is not a relay invocation.
    #[test]
    fn the_relay_argument_vector_round_trips() {
        let argv = words(&["-bash", "-c", "--exec x -- y", "--"]);
        let relay = relay_argv(b"/opt/ah/ah-command-relay", b"/bin/bash", &argv);
        assert_eq!(
            relay[..4],
            words(&["/opt/ah/ah-command-relay", "--exec", "/bin/bash", "--"])[..]
        );
        assert_eq!(
            parse_relay_argv(&relay),
            Some((b"/bin/bash".to_vec(), argv.clone()))
        );
        assert_eq!(
            parse_relay_argv(&words(&["relay", "--exec", "/bin/sh", "--"])),
            None
        );
        assert_eq!(
            parse_relay_argv(&words(&["relay", "--exec", "", "--", "sh"])),
            None
        );
        assert_eq!(
            parse_relay_argv(&words(&["relay", "/bin/sh", "--", "sh"])),
            None
        );
        assert_eq!(
            parse_relay_argv(&words(&["relay", "--exec", "/bin/sh", "sh"])),
            None
        );
        assert_eq!(parse_relay_argv::<Vec<u8>>(&[]), None);
    }

    /// The relay is recognised by its executable or `argv[0]` file name,
    /// never by a command it runs.
    #[test]
    fn the_relay_is_recognised_by_its_image() {
        let args = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect::<Vec<_>>();
        assert!(is_command_relay(
            "/nix/store/x/bin/ah-command-relay",
            &args(&[
                "ah-command-relay",
                "--exec",
                "/bin/sh",
                "--",
                "sh",
                "-c",
                "true"
            ])
        ));
        assert!(is_command_relay(
            "<unknown>",
            &args(&["/opt/ah/ah-command-relay"])
        ));
        assert!(is_command_relay("C:\\ah\\ah-command-relay.exe", &args(&[])));
        assert!(!is_command_relay(
            "/bin/sh",
            &args(&["sh", "-c", "ah-command-relay"])
        ));
        assert!(!is_command_relay("/bin/ah-command-relay-x", &args(&["x"])));
    }

    /// The relay runs quiet — its standard error is the command's — and the
    /// agent's own setting is saved for the command.
    #[test]
    fn the_relays_environment_silences_the_shim_and_saves_the_agents_setting() {
        let env = words(&["PATH=/bin", "STACKABLE_HOOKS_LOG=1", "AH_CMDTRACE_LOG=1"]);
        let quiet = quiet_relay_env(&env);
        let text: Vec<String> =
            quiet.iter().map(|entry| String::from_utf8_lossy(entry).into_owned()).collect();
        assert!(text.contains(&"PATH=/bin".to_string()), "{text:?}");
        assert!(
            text.contains(&"STACKABLE_HOOKS_LOG=0".to_string()),
            "{text:?}"
        );
        assert!(text.contains(&"AH_CMDTRACE_LOG=0".to_string()), "{text:?}");
        assert!(
            text.contains(&"AH_COMMAND_RELAY_SAVED_STACKABLE_HOOKS_LOG=1".to_string()),
            "the agent's value is saved for the command: {text:?}"
        );
        assert!(
            text.contains(&"AH_COMMAND_RELAY_SAVED_AH_CMDTRACE_LOG=1".to_string()),
            "{text:?}"
        );
        // Unset in the agent: silenced for the relay, with nothing saved, so
        // the relay removes it again for the command.
        let bare = quiet_relay_env(&words(&["PATH=/bin"]));
        let text: Vec<String> =
            bare.iter().map(|entry| String::from_utf8_lossy(entry).into_owned()).collect();
        assert!(text.contains(&"AH_CMDTRACE_LOG=0".to_string()), "{text:?}");
        assert!(
            !text.iter().any(|entry| entry.starts_with(SAVED_PREFIX)),
            "nothing to save: {text:?}"
        );
        // A saved entry from an outer relay does not survive into an inner one.
        let nested = quiet_relay_env(&words(&["AH_COMMAND_RELAY_SAVED_AH_CMDTRACE_LOG=9"]));
        let text: Vec<String> =
            nested.iter().map(|entry| String::from_utf8_lossy(entry).into_owned()).collect();
        assert!(
            !text.iter().any(|entry| entry.contains("=9")),
            "a stale saved value is dropped: {text:?}"
        );
    }

    /// The spawn-time selection is the monitor's: a command-string shell, not
    /// an internal shell, a package script, a marked launch wrapper or the
    /// relay; other programs are never interposed on.
    #[test]
    fn interposition_follows_the_monitors_selection() {
        let env = words(&["PATH=/bin"]);
        assert!(interposes_on(
            b"/bin/bash",
            &words(&["bash", "-c", "make"]),
            &env,
            10
        ));
        assert!(interposes_on(
            b"/bin/zsh",
            &words(&["/bin/zsh", "-lc", "make"]),
            &env,
            10
        ));
        assert!(!interposes_on(
            b"/bin/bash",
            &words(&["bash", "script.sh"]),
            &env,
            10
        ));
        assert!(!interposes_on(
            b"/usr/bin/node",
            &words(&["node", "-c", "x"]),
            &env,
            10
        ));
        // A launch wrapper Agent Harbor marked: its marker names the spawner.
        let marked = words(&["PATH=/bin", "AH_AGENT_LAUNCHED_BY=10"]);
        assert!(!interposes_on(
            b"/bin/sh",
            &words(&["sh", "-c", "agent"]),
            &marked,
            10
        ));
        assert!(interposes_on(
            b"/bin/sh",
            &words(&["sh", "-c", "agent"]),
            &marked,
            11
        ));
        // Claude Code's harness shells, and its tool shells.
        let harness = words(&["AI_AGENT=claude-code_2-1-272_harness"]);
        assert!(!interposes_on(
            b"/bin/zsh",
            &words(&["zsh", "-c", "x"]),
            &harness,
            10
        ));
        let tool = words(&["AI_AGENT=claude-code_2-1-272_agent"]);
        assert!(interposes_on(
            b"/bin/zsh",
            &words(&["zsh", "-c", "x"]),
            &tool,
            10
        ));
        // A package runner's script.
        let npm = words(&["npm_lifecycle_event=npx", "npm_lifecycle_script=mcp-server"]);
        assert!(!interposes_on(
            b"/bin/sh",
            &words(&["sh", "-c", "mcp-server"]),
            &npm,
            10
        ));
        // The relay itself, whose argument vector names a shell.
        let relay = relay_argv(
            b"/x/ah-command-relay",
            b"/bin/sh",
            &words(&["sh", "-c", "x"]),
        );
        assert!(!interposes_on(b"/x/ah-command-relay", &relay, &env, 10));
        // The command supervisor's own re-execution is launch plumbing, not a
        // command the agent waits on: interposing on it makes the relay run
        // `/proc/self/exe`, which is the relay itself.
        let supervisor = words(&[
            "/proc/self/exe",
            COMMAND_SUPERVISOR_ARGUMENT,
            "sh",
            "-c",
            "agent",
        ]);
        assert!(!interposes_on(b"/proc/self/exe", &supervisor, &env, 10));
    }
}
