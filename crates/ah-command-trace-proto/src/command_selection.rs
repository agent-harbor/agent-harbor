// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What counts as **a command** an agent runs — the selection the live
//! Anti-Halting Monitor (`specs/Agent-Anti-Halting.md` § "Live command
//! execution", `ah_agents::command_trace_bridge::live_anti_halting`) applies
//! to every process the command-trace shim reports, shared with the shim
//! itself, which applies the same selection **at spawn time** to decide which
//! spawns the `auto_background` takeover transport interposes on
//! ([`crate::command_relay`]; Agent Notification Channel M11 phase 2b).
//!
//! A command is a **shell invoked on a command string**
//! ([`invokes_shell_command`]) that is not one of the agent's **internal
//! shells** ([`agent_internal_shell`]) nor a **package runner's script**
//! ([`is_package_script`]). Every predicate here is a pure function of a
//! process's argument vector and environment, so the shim (loaded into every
//! traced process, deliberately small) and the monitor cannot disagree about
//! what a command is.

/// Shells whose command-string invocation is the unit a live monitor watches.
pub const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "mksh",
    "ash",
    "fish",
    "pwsh",
    "powershell",
    "cmd",
];

/// What every Agent Harbor compaction-observer hook command starts with,
/// before its log path (`ah_agents::agent_compaction::launch::hook_command`):
/// the live Anti-Halting Monitor recognises Agent Harbor's own hook by it and
/// never takes it for a command the agent runs.
pub const OBSERVER_HOOK_PREFIX: &str =
    "{ printf '%s\\t' \"$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)\"; cat; echo; } >> ";

/// Whether `executable args…` runs a shell on a command string — the form
/// an agent runs a tool command in (see the module documentation).
///
/// The shell may be the program itself or follow a wrapper in the argument
/// vector (`sandbox-exec -p … -- bash -lc …`). The command-string flag must
/// be one of the shell's **leading options**, before its first operand: in
/// `bash -e /nix/store/…/codex -c model=…` (a wrapper script run with Codex's
/// own `-c` overrides) `bash` runs a script file, and the `-c` is the
/// script's. See [`runs_command_string`] for each shell's options.
pub fn invokes_shell_command(executable: &str, args: &[String]) -> bool {
    let words: Vec<&str> =
        std::iter::once(executable).chain(args.iter().map(String::as_str)).collect();
    words.iter().enumerate().any(|(index, word)| {
        shell_name(word).is_some_and(|shell| runs_command_string(shell, &words[index + 1..]))
    })
}

/// The shell `word` names (by its file name, case-insensitively, without a
/// `.exe` suffix), if it is one.
pub fn shell_name(word: &str) -> Option<&'static str> {
    let file = word.rsplit(['/', '\\']).next()?;
    let name = file.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    SHELLS.iter().copied().find(|shell| *shell == name)
}

/// Whether a process's image is a shell (by its executable or argv[0]; a
/// login shell's argv[0] is `-zsh`).
pub fn is_shell_image(executable: &str, args: &[String]) -> bool {
    shell_name(executable).is_some()
        || args
            .first()
            .is_some_and(|arg0| shell_name(arg0.strip_prefix('-').unwrap_or(arg0)).is_some())
}

/// Whether `shell`, given the arguments that follow it, runs a command
/// string: the command-string option among its leading options — those
/// before the first operand (or `--`), skipping the values of the options
/// that take one.
///
/// * `sh`, `bash`, `zsh`, `dash`, `ksh`, `mksh`, `ash`: `-c`, alone or in a
///   cluster (`-lc`, `-ec`); `-o`/`+o` and bash's `-O`/`+O` take an option
///   name, bash's `--rcfile`/`--init-file` a file
///   (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/sh.html>,
///   <https://www.gnu.org/software/bash/manual/bash.html#Invoking-Bash>,
///   <https://zsh.sourceforge.io/Doc/Release/Invocation.html>).
/// * `fish`: `-c`/`--command`; `-C`/`--init-command`, `-d`/`--debug`,
///   `-o`/`--debug-output`, `-f`/`--features`, `--profile`,
///   `--profile-startup` take a value
///   (<https://fishshell.com/docs/current/cmds/fish.html>).
/// * `cmd`: `/c` or `/k` among its leading switches
///   (<https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/cmd>).
/// * `pwsh` / `powershell`: `-Command` (`-c`) or `-EncodedCommand`
///   (`-e`, `-ec`); `-File` (`-f`) runs a script; the parameters that take a
///   value are skipped with it; the first positional argument is a command
///   for Windows PowerShell and a script file for PowerShell 7
///   (<https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_pwsh>,
///   <https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_powershell_exe>).
pub fn runs_command_string(shell: &str, rest: &[&str]) -> bool {
    let mut words = rest.iter().copied();
    match shell {
        "cmd" => {
            for word in words {
                let Some(switch) = word.strip_prefix('/') else {
                    return false;
                };
                let switch = switch.to_ascii_lowercase();
                if switch.starts_with('c') || switch.starts_with('k') {
                    return true;
                }
            }
            false
        }
        "pwsh" | "powershell" => {
            const COMMAND: &[&str] = &["command", "c", "encodedcommand", "e", "ec", "enc"];
            const FILE: &[&str] = &["file", "f"];
            const TAKES_VALUE: &[&str] = &[
                "executionpolicy",
                "ep",
                "ex",
                "workingdirectory",
                "wd",
                "inputformat",
                "inp",
                "if",
                "outputformat",
                "o",
                "of",
                "windowstyle",
                "w",
                "configurationname",
                "config",
                "custompipename",
                "settingsfile",
                "settings",
                "version",
                "v",
                "psconsolefile",
                "encodedarguments",
                "encodeda",
                "ea",
                "configurationfile",
            ];
            while let Some(word) = words.next() {
                let Some(parameter) = word.strip_prefix('-').or_else(|| word.strip_prefix('/'))
                else {
                    // A positional argument: a command for Windows PowerShell,
                    // a script file for PowerShell 7.
                    return shell == "powershell";
                };
                let parameter = parameter.trim_start_matches('-').to_ascii_lowercase();
                let parameter = parameter.split(':').next().unwrap_or_default();
                if COMMAND.contains(&parameter) {
                    return true;
                }
                if FILE.contains(&parameter) {
                    return false;
                }
                if TAKES_VALUE.contains(&parameter) {
                    let _ = words.next();
                }
            }
            false
        }
        "fish" => {
            while let Some(word) = words.next() {
                if word == "--" || word == "-" {
                    return false;
                }
                if let Some(long) = word.strip_prefix("--") {
                    let (name, inline_value) = match long.split_once('=') {
                        Some((name, _)) => (name, true),
                        None => (long, false),
                    };
                    if name == "command" {
                        return true;
                    }
                    if !inline_value
                        && matches!(
                            name,
                            "init-command"
                                | "debug"
                                | "debug-output"
                                | "features"
                                | "profile"
                                | "profile-startup"
                        )
                    {
                        let _ = words.next();
                    }
                    continue;
                }
                let Some(cluster) = word.strip_prefix('-').filter(|cluster| !cluster.is_empty())
                else {
                    return false;
                };
                for (position, option) in cluster.char_indices() {
                    if option == 'c' {
                        return true;
                    }
                    if matches!(option, 'C' | 'd' | 'o' | 'f') {
                        // The value is the rest of the cluster, or the next word.
                        if position + option.len_utf8() == cluster.len() {
                            let _ = words.next();
                        }
                        break;
                    }
                }
            }
            false
        }
        _ => {
            while let Some(word) = words.next() {
                if word == "--" || word == "-" {
                    return false;
                }
                if let Some(long) = word.strip_prefix("--") {
                    if !long.contains('=') && matches!(long, "rcfile" | "init-file" | "emulate") {
                        let _ = words.next();
                    }
                    continue;
                }
                let (dash, cluster) = match (word.strip_prefix('-'), word.strip_prefix('+')) {
                    (Some(cluster), _) => (true, cluster),
                    (None, Some(cluster)) => (false, cluster),
                    (None, None) => return false,
                };
                if cluster.is_empty() {
                    return false;
                }
                for option in cluster.chars() {
                    if option == 'c' && dash {
                        return true;
                    }
                    if matches!(option, 'o' | 'O') {
                        // `-o name`: the option's name is the next word.
                        let _ = words.next();
                        break;
                    }
                }
            }
            false
        }
    }
}

/// The value of `name` in an environment block (`NAME=value` entries).
pub fn env_value<'a>(env: &'a [Vec<u8>], name: &str) -> Option<&'a [u8]> {
    env.iter()
        .find_map(|entry| entry.strip_prefix(name.as_bytes())?.strip_prefix(b"="))
}

/// Why a shell the agent starts is one it runs for itself rather than a
/// command it waits on, if it is one — told by what the shell's start shows
/// (its environment, its argument vector), as the agents themselves mark it
/// (references are to their sources), never by guessing at what the command
/// does. Such a shell, and everything it runs, is never monitored:
///
/// * **Agent Harbor's own hooks** — the notification hook
///   (`ah agent notification-hook`), the snapshot hook (`ah agent fs
///   snapshot`) and the compaction observer
///   ([`OBSERVER_HOOK_PREFIX`]) that Agent
///   Harbor installs into Claude Code, Codex and Gemini CLI, which run them
///   through a shell;
/// * **the agent's harness, not its command tool** — Claude Code sets
///   `AI_AGENT=claude-code_<version>_harness` on itself (so on its hooks,
///   status line, shell-environment snapshot, probes and helper shells, which
///   inherit it) and overrides it with `…_agent` for the shells of its Bash
///   tool (`p8n()` and the tool environment in the 2.1.300 bundle);
/// * **hooks the agents mark** — Gemini CLI runs a hook with
///   `GEMINI_PROJECT_DIR` and without the `GEMINI_CLI=1` its tool shells get
///   (`hookRunner.ts`), Qwen Code with `QWEN_PROJECT_DIR` and without
///   `QWEN_CODE=1`, Grok with `GROK_HOOK_EVENT`;
/// * **shell-environment snapshots and probes** — the login shell Claude Code
///   and Codex start to capture the user's shell into a snapshot file (its
///   script writes `# Snapshot file`; Claude's starts `SNAPSHOT_FILE=`; Codex
///   validates the file with `set -e; . "…/shell_snapshots/…"`), Grok's and
///   Cursor's state captures (`__GROK_INIT_STATE_MARKER__`,
///   `__CURSOR_STATE_MARKER__`), and the environment probes `-c env`,
///   `-c 'env -0'` and `-c 'echo $PATH'` (Claude Code, Goose);
pub fn agent_internal_shell(args: &[Vec<u8>], env: &[Vec<u8>]) -> Option<&'static str> {
    let strings = args.get(1..).unwrap_or_default();
    let any_string = |test: &dyn Fn(&[u8]) -> bool| strings.iter().any(|arg| test(arg));
    let has = |name: &str| env_value(env, name).is_some();

    if any_string(&|arg| is_agent_harbor_hook_command(arg)) {
        return Some("it is a hook Agent Harbor installed in the agent");
    }
    if env_value(env, "AI_AGENT").is_some_and(|value| value.ends_with(b"_harness")) {
        return Some(
            "the agent's harness started it (AI_AGENT …_harness: a hook, the status line, the \
             shell-environment snapshot, a probe), not its command tool",
        );
    }
    if (has("GEMINI_PROJECT_DIR") && !has("GEMINI_CLI"))
        || (has("QWEN_PROJECT_DIR") && !has("QWEN_CODE"))
        || has("GROK_HOOK_EVENT")
    {
        return Some("it is one of the agent's hooks");
    }
    let snapshot = any_string(&|arg| {
        contains(arg, b"# Snapshot file")
            || arg.starts_with(b"SNAPSHOT_FILE=")
            || (arg.starts_with(b"set -e; . ") && contains(arg, b"shell_snapshots/"))
            || contains(arg, b"__GROK_INIT_STATE_MARKER__")
            || contains(arg, b"__CURSOR_STATE_MARKER__")
    });
    let probe = strings.last().is_some_and(|last| {
        matches!(
            last.as_slice(),
            b"env" | b"env -0" | b"echo $PATH" | b"echo \"$PATH\""
        )
    });
    if snapshot || probe {
        return Some("it captures the user's shell environment for the agent");
    }
    None
}

/// Whether a shell is a package runner's script: npm and `npx`
/// (`@npmcli/run-script`) run a package's script or bin as
/// `sh -c <script>`, exporting `npm_lifecycle_event` and the script as
/// `npm_lifecycle_script`
/// (<https://docs.npmjs.com/cli/v11/using-npm/scripts#environment>). Only a
/// shell whose own command string is that script is the runner's: the
/// agent's commands inherit the variables when the agent itself was started
/// by npm, but their command strings are the agent's. Started by an
/// agent-side process (not inside a command), it is launch plumbing — `npx`
/// starting a package's program: the agent itself when the user starts it
/// with `npx @google/gemini-cli`, or a helper such as an
/// `npx -y @modelcontextprotocol/…` server — never a command the agent waits
/// on; the program it starts is agent-side like any other.
pub fn is_package_script(args: &[Vec<u8>], env: &[Vec<u8>]) -> bool {
    match (
        env_value(env, "npm_lifecycle_event"),
        env_value(env, "npm_lifecycle_script"),
    ) {
        (Some(_), Some(script)) => {
            !script.is_empty() && args.iter().skip(1).any(|arg| arg.starts_with(script))
        }
        _ => false,
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Whether the command string `command` runs one of the hooks Agent Harbor
/// installs into agents: `<ah> agent notification-hook …`
/// (`NotificationHookLaunch`), `<ah> agent fs snapshot …` (the snapshot
/// hook), or the compaction observer
/// ([`OBSERVER_HOOK_PREFIX`]).
pub fn is_agent_harbor_hook_command(command: &[u8]) -> bool {
    if command.starts_with(OBSERVER_HOOK_PREFIX.as_bytes()) {
        return true;
    }
    let text = String::from_utf8_lossy(command);
    let words = shell_words::split(&text)
        .unwrap_or_else(|_| text.split_whitespace().map(str::to_owned).collect());
    words.iter().enumerate().any(|(index, word)| {
        let rest = &words[index + 1..];
        is_agent_harbor_program(word)
            && (rest.starts_with(&["agent".to_owned(), "notification-hook".to_owned()])
                || rest.starts_with(&["agent".to_owned(), "fs".to_owned(), "snapshot".to_owned()]))
    })
}

/// Whether the program word `word` (a path or a bare name) is Agent Harbor's
/// `ah`. That covers `ah` itself, `ah.exe`, and `.ah-wrapped`, the binary that
/// Nix's `makeWrapper` script `bin/ah` executes. A Nix-installed `ah` reports
/// its `std::env::current_exe()` as `.ah-wrapped`, so the command lines it
/// builds from it (the monitor bootstrap, the notification hook) name that
/// file.
pub fn is_agent_harbor_program(word: &str) -> bool {
    let program = word.rsplit(['/', '\\']).next().unwrap_or_default();
    matches!(program, "ah" | "ah.exe" | ".ah-wrapped")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Agent Harbor's program is recognised by every name it runs under, and
    /// only by those names.
    #[test]
    fn agent_harbor_is_recognised_by_every_name_it_runs_under() {
        for word in [
            "ah",
            "/usr/local/bin/ah",
            "C:\\Tools\\ah.exe",
            "/nix/store/x-agent-harbor-cli/bin/.ah-wrapped",
        ] {
            assert!(is_agent_harbor_program(word), "{word}");
        }
        for word in [
            "/usr/bin/aha",
            "/nix/store/x/bin/.aha-wrapped",
            "ah-command-relay",
            "",
        ] {
            assert!(!is_agent_harbor_program(word), "{word}");
        }
    }

    /// The hooks Agent Harbor installs are recognised by whichever `ah`
    /// path they name, including a Nix install's `.ah-wrapped`.
    #[test]
    fn agent_harbor_hooks_are_recognised_through_the_nix_wrapper() {
        for command in [
            "ah agent fs snapshot --provider auto",
            "/nix/store/x/bin/.ah-wrapped agent fs snapshot --recorder-socket /r.sock",
            "/nix/store/x/bin/.ah-wrapped agent notification-hook --event pre-tool-use",
        ] {
            assert!(
                is_agent_harbor_hook_command(command.as_bytes()),
                "{command}"
            );
        }
        assert!(!is_agent_harbor_hook_command(
            b"/nix/store/x/bin/.ah-wrapped agent monitor --session=s"
        ));
    }
}
