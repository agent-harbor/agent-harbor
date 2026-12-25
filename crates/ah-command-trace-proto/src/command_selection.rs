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
    if any_string(&|arg| runs_agent_harbor_notifications(arg)) {
        return Some("it runs Agent Harbor's `ah agent notifications`, which waits by design");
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

/// Whether the command string `command` runs the session's notification
/// channel, `<ah> agent notifications` or its alias `<ah> agent monitor`, and
/// nothing else but the harmless setup an agent's tool wraps a command in
/// ([`SETUP_COMMANDS`]: sourcing a shell snapshot, `setopt`, `unalias`, `cd`,
/// `pwd -P` …). Commands are separated by `&&`, `||`, `;`, `|`, `&`, braces,
/// parentheses and newlines; a command's word may follow environment
/// assignments, redirections and `exec`, `command` or `nohup`. The argument of
/// an `eval` is read the same way, since Claude Code's tools wrap every
/// command in one (`… && eval '<command>' < /dev/null && pwd -P …`).
///
/// In a shell Claude Code's tools started ([`claude_code_command`]) only the
/// command it was given is read: what Claude Code runs before it is its own.
///
/// A shell that also runs anything else (`ah agent notifications & cargo
/// test`), or that only mentions the channel (`grep 'ah agent monitor'
/// log`), is not the channel's: what else it runs may be a command the agent
/// waits on.
pub fn runs_agent_harbor_notifications(command: &[u8]) -> bool {
    let text = String::from_utf8_lossy(command);
    let runs_only_channel = match claude_code_command(&text) {
        // One `eval` deep: the wrapper's own.
        Some(command) => shell_runs_only_notifications(&command, 1),
        None => shell_runs_only_notifications(&text, 0),
    };
    runs_only_channel == Some(true)
}

/// The command a tool of Claude Code was given, from the command string of
/// the shell the tool runs it in; `None` when the string is not such a shell's.
///
/// Claude Code sources the snapshot it took of the user's shell, runs a
/// prelude of its own that changes between versions (options, `unalias`, an
/// `LD_LIBRARY_PATH` clean-up, a guard program for `rm`), and then the
/// command as the quoted argument of an `eval`:
/// `source …/shell-snapshots/snapshot-….sh … && eval '<command>' < /dev/null
/// && pwd -P >| <file>`. The end is read from the last word backwards, so a
/// command whose own text looks like it stays inside its quoted word.
fn claude_code_command(text: &str) -> Option<String> {
    const SNAPSHOT: &str = "/shell-snapshots/snapshot-";
    let words = shell_words::split(text).ok()?;
    let [source, snapshot, ..] = words.as_slice() else {
        return None;
    };
    if source != "source" || !snapshot.contains(SNAPSHOT) {
        return None;
    }
    let end = words.len().checked_sub(10)?;
    let tail: Vec<&str> = words[end..].iter().map(String::as_str).collect();
    match tail[..] {
        [
            "&&",
            "eval",
            command,
            "<",
            "/dev/null",
            "&&",
            "pwd",
            "-P",
            ">|",
            _,
        ] => Some(command.to_owned()),
        _ => None,
    }
}

/// The commands a tool's wrapper runs around the command it was given, and
/// that never wait on anything: none of them makes a shell a command.
const SETUP_COMMANDS: &[&str] = &[
    "source", ".", "setopt", "unsetopt", "builtin", "unalias", "unset", "shopt", "true", ":",
    "pwd", "cd", "export",
];

/// For the command string `text` at `eval` nesting `depth`: `None` when it
/// runs a command other than the channel and setup, else whether it runs the
/// channel.
fn shell_runs_only_notifications(text: &str, depth: u8) -> Option<bool> {
    const MAX_EVAL_DEPTH: u8 = 2;
    // Newlines separate commands; `shell_words` would take them for spaces.
    let text = text.replace('\n', " ; ");
    let words = shell_words::split(&text)
        .unwrap_or_else(|_| text.split_whitespace().map(str::to_owned).collect());
    let separator = |word: &str| {
        matches!(
            word,
            "&&" | "||" | ";" | "|" | "&" | "{" | "}" | "(" | ")" | "!"
        )
    };
    let mut runs_channel = false;
    let mut at_command_start = true;
    for (index, word) in words.iter().enumerate() {
        if separator(word) {
            at_command_start = true;
            continue;
        }
        let ends_command = (word.ends_with(';') || word.ends_with('&')) && word.len() > 1;
        if !at_command_start {
            at_command_start = ends_command;
            continue;
        }
        let command = word.trim_end_matches([';', '&']);
        if is_assignment(command)
            || is_redirection(command)
            || matches!(command, "exec" | "command" | "nohup")
        {
            at_command_start = true;
            continue;
        }
        at_command_start = ends_command;
        if command == "eval" {
            let argument: Vec<&str> = words[index + 1..]
                .iter()
                .map(String::as_str)
                .take_while(|word| !separator(word))
                .collect();
            if depth >= MAX_EVAL_DEPTH {
                return None;
            }
            runs_channel |= shell_runs_only_notifications(&argument.join(" "), depth + 1)?;
            continue;
        }
        let rest = &words[index + 1..];
        if is_agent_harbor_program(command)
            && rest.first().is_some_and(|next| next == "agent")
            && rest
                .get(1)
                .is_some_and(|next| matches!(next.as_str(), "notifications" | "monitor"))
        {
            runs_channel = true;
            continue;
        }
        if !SETUP_COMMANDS.contains(&command) {
            return None;
        }
    }
    Some(runs_channel)
}

/// Whether `word` is a redirection (`<`, `>|`, `2>/dev/null`, `2>&1`).
fn is_redirection(word: &str) -> bool {
    word.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(['<', '>'])
}

/// Whether `word` is a shell variable assignment (`NAME=value`).
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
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

    /// The command string of the `/bin/zsh -c` wrapper that Claude Code's
    /// `Monitor` tool ran for the session's own `ah agent monitor` on macOS,
    /// as evidence bundle 6141108e (m4, 2026-12-10) recorded it. `/bin/zsh`
    /// runs untraced there, so this string is all the monitor ever sees of it.
    const MACOS_MONITOR_WRAPPER: &str = r#"source /Users/zahary/.claude/shell-snapshots/snapshot-zsh-1796875673600-ozih1j.sh 2>/dev/null || true && setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_EQUALS 2>/dev/null || true && { \builtin unalias -- 'which'; \builtin unset -f -- 'which'; } >/dev/null 2>&1 || true && { \builtin unalias -- 'unsetenv'; \builtin unset -f -- 'unsetenv'; } >/dev/null 2>&1 || true && eval 'AH_SESSION_ID=5fc96621-f580-4e9c-a984-aa223ec5617f /nix/store/6jw9z5w8bi4nrky972b2h1smx6zgkbjj-agent-harbor-cli-0.6.23/bin/.ah-wrapped agent monitor '"'"'--session=5fc96621-f580-4e9c-a984-aa223ec5617f'"'"' '"'"'--database=/Users/zahary/Library/Application Support/agent-harbor/daemon.sqlite'"'"'' < /dev/null && pwd -P >| /tmp/claude-1dd1-cwd"#;

    fn internal(argv: &[&str]) -> Option<&'static str> {
        let args: Vec<Vec<u8>> = argv.iter().map(|word| word.as_bytes().to_vec()).collect();
        agent_internal_shell(&args, &[])
    }

    /// A shell that runs the session's notification channel is one the agent
    /// runs for itself, told from its command string alone: directly, after
    /// environment assignments, or inside the `eval` Claude Code's tools wrap
    /// every command in.
    #[test]
    fn a_shell_running_the_notification_channel_is_internal() {
        for argv in [
            &["/bin/zsh", "-c", MACOS_MONITOR_WRAPPER][..],
            &[
                "/bin/zsh",
                "-c",
                "AH_SESSION_ID=s ah agent monitor --session=s",
            ],
            &[
                "/nix/store/x-bash/bin/bash",
                "-c",
                "source /h/.claude/shell-snapshots/snapshot-bash-1.sh 2>/dev/null || true \
                 && eval 'AH_SESSION_ID=s /nix/store/x-ah/bin/.ah-wrapped agent notifications \
                 '\"'\"'--session=s'\"'\"'' < /dev/null && pwd -P >| /tmp/cwd",
            ],
            &[
                "/bin/sh",
                "-c",
                "exec /usr/local/bin/ah agent notifications --since 12",
            ],
            // Commands on separate lines.
            &[
                "/bin/bash",
                "-lc",
                "cd /w\nah agent notifications --since 3",
            ],
        ] {
            assert!(internal(argv).is_some(), "{argv:?}");
        }
    }

    /// What Claude Code 2.1.358 puts before the command in every tool shell:
    /// the user's shell snapshot, a clean-up of `LD_LIBRARY_PATH` inside an
    /// `eval` of its own, and a guard program for `rm`. Read from a Bash tool
    /// shell on Linux on 2026-12-24, with the paths shortened.
    const CLAUDE_CODE_PRELUDE: &str =
        include_str!("../tests/fixtures/claude-code-shell-prelude.txt");

    /// The parts of [`CLAUDE_CODE_PRELUDE`] that run something other than
    /// shell setup start here; the second also ends the first.
    const LIBRARY_PATH_PART: &str = " && { 'eval' ";
    const RM_GUARD_PART: &str = " && { { \\builtin test -x ";

    /// The command string Claude Code runs `command` in, behind `prelude`.
    fn claude_code_shell(prelude: &str, command: &str) -> String {
        format!(
            "{} && eval {} < /dev/null && pwd -P >| /tmp/claude-1-cwd",
            prelude.trim_end(),
            shell_words::quote(command)
        )
    }

    /// The channel is recognised whatever Claude Code itself runs before the
    /// command: its prelude is not something the agent waits on.
    #[test]
    fn the_channel_is_recognised_behind_claude_codes_prelude() {
        let library_path = CLAUDE_CODE_PRELUDE.find(LIBRARY_PATH_PART).expect("library path part");
        let rm_guard = CLAUDE_CODE_PRELUDE.find(RM_GUARD_PART).expect("rm guard part");
        assert!(library_path < rm_guard);
        let without_rm_guard = &CLAUDE_CODE_PRELUDE[..rm_guard];
        let without_library_path = format!(
            "{}{}",
            &CLAUDE_CODE_PRELUDE[..library_path],
            &CLAUDE_CODE_PRELUDE[rm_guard..]
        );
        for prelude in [
            CLAUDE_CODE_PRELUDE,
            without_rm_guard,
            without_library_path.as_str(),
        ] {
            for command in [
                "ah agent notifications --session=s",
                "AH_SESSION_ID=s /nix/store/x-ah/bin/.ah-wrapped agent monitor '--session=s'",
                "cd /w\nah agent notifications --since 3",
            ] {
                let shell = claude_code_shell(prelude, command);
                assert!(internal(&["/bin/zsh", "-c", &shell]).is_some(), "{shell}");
            }
        }
    }

    /// Behind the same prelude, a command that is not only the channel stays
    /// a command, and so does a shell that is not Claude Code's own.
    #[test]
    fn other_commands_behind_claude_codes_prelude_stay_commands() {
        for command in [
            "cargo test",
            "ah agent notifications & cargo test",
            "cargo test\nah agent monitor",
            "grep 'ah agent monitor' notes.txt",
            "ah agent monitor | tee monitor.log",
            // The end of a wrapper inside the command is the command's text.
            "cargo test && eval 'ah agent notifications' < /dev/null && pwd -P >| /tmp/x",
        ] {
            let shell = claude_code_shell(CLAUDE_CODE_PRELUDE, command);
            assert_eq!(internal(&["/bin/zsh", "-c", &shell]), None, "{shell}");
        }
        // The wrapper's end alone does not make a shell Claude Code's.
        let shell = claude_code_shell("cargo test", "ah agent notifications");
        assert_eq!(internal(&["/bin/bash", "-c", &shell]), None, "{shell}");
    }

    /// Only a shell that runs the channel: one that merely mentions it, or
    /// runs another `ah agent` subcommand, is a command like any other.
    #[test]
    fn a_shell_that_only_mentions_the_notification_channel_is_a_command() {
        for argv in [
            &["/bin/zsh", "-c", "grep 'ah agent monitor' notes.txt"][..],
            &["/bin/bash", "-c", "echo ah agent notifications"],
            &[
                "/bin/bash",
                "-c",
                "eval 'grep \"ah agent monitor\" notes.txt'",
            ],
            &["/bin/bash", "-c", "ah agent pty-snapshot cmd-1"],
            &["/bin/bash", "-c", "cargo build"],
            // The channel beside other work: the work may be a command.
            &["/bin/bash", "-c", "ah agent notifications & cargo test"],
            &[
                "/bin/bash",
                "-c",
                "nohup ah agent notifications >log 2>&1 & cargo test",
            ],
            &["/bin/bash", "-c", "ah agent monitor | tee monitor.log"],
            &["/bin/zsh", "-c", "cd /w\ncargo test\nah agent monitor"],
            // A separator inside quotes is an argument, not a separator.
            &["/bin/bash", "-c", "echo 'x;' ah agent monitor"],
        ] {
            assert_eq!(internal(argv), None, "{argv:?}");
        }
    }
}
