// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which program answers when Agent Harbor starts Cursor CLI.
//!
//! Cursor CLI is found by its file name, `cursor-agent`
//! ([`crate::binary_resolver`]), and that name is not Cursor's alone: the
//! Grok package installs a `cursor-agent` launcher that runs Grok. A Cursor
//! CLI launch is meant for Cursor CLI only. So before a launch, a sign-in,
//! an ACP client or a model probe starts the program,
//! [`ensure_program_is_cursor_cli`] asks it for its version, with none of
//! Cursor's credentials in its environment, and lets the launch go on only
//! when the answer is Cursor CLI's own (`specs/3rd-Party-Agents/Cursor-CLI.md`
//! § "Which program answers as `cursor-agent`").

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use ah_domain_types::AcpLaunchCommand;

use crate::traits::{AgentError, AgentResult};

/// Cursor's credential and endpoint variables. None of them is in the
/// environment of the version probe.
const CURSOR_CREDENTIAL_ENV: [&str; 3] =
    ["CURSOR_API_KEY", "CURSOR_AUTH_TOKEN", "CURSOR_API_ENDPOINT"];

/// `<binary> --version` in the environment of the check's probe
/// ([`probe_command`]). Cursor CLI's own version probe runs it too.
#[cfg_attr(not(feature = "cursor-cli"), allow(dead_code))]
pub(crate) fn version_probe(binary: &str) -> tokio::process::Command {
    probe_command(binary, &["--version".to_string()], &ProbeContext::default())
}

/// What the probe takes from the launch it stands in for: the `PATH` and
/// working directory the program is started with, the variables the launch
/// removes, and the command the launch starts the program through. Never the
/// launch's other variables. `ProbeContext::default()`: the program is
/// started directly by this process, with its `PATH` and directory.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProbeContext<'a> {
    /// The launch's `PATH`, when it sets one. A bare name is found on it.
    pub path: Option<&'a OsStr>,
    /// The launch's working directory, when this process changes into it.
    pub working_dir: Option<&'a Path>,
    /// The variables the launch removes.
    pub env_remove: &'a [String],
    /// The program and arguments the launch starts the program through, such
    /// as a helper that runs it as the session's user, ending where the
    /// program follows. Empty: the program is started directly.
    pub wrapper: &'a [String],
}

/// `<program> <arguments…>`, through the context's wrapper when it has one,
/// in the environment an agent Agent Harbor starts gets, less the launch's
/// own variables: none of the control-plane
/// variables an ACP agent never gets (`ACP_AGENT_FORBIDDEN_ENV_KEYS`), none
/// of the launch's removed variables, and none of Cursor's credentials or
/// endpoints; with the launch's `PATH` and working directory. The bounded
/// probe that runs it removes a server's secrets
/// ([`crate::installed_version::bounded_probe_output`]).
fn probe_command(
    program: &str,
    arguments: &[String],
    context: &ProbeContext<'_>,
) -> tokio::process::Command {
    let mut command = match context.wrapper.split_first() {
        Some((wrapper, wrapper_arguments)) => {
            let mut command = tokio::process::Command::new(wrapper);
            command.args(wrapper_arguments).arg(program);
            command
        }
        None => crate::binary_resolver::agent_command(program),
    };
    command.args(arguments);
    if let Some(path) = context.path {
        command.env("PATH", path);
    }
    if let Some(dir) = context.working_dir {
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut command, dir);
    }
    for name in context.env_remove {
        command.env_remove(name);
    }
    remove_launch_variables(&mut command);
    command
}

/// Remove the control-plane variables an ACP agent never gets
/// (`ACP_AGENT_FORBIDDEN_ENV_KEYS`) and Cursor's credentials and endpoints.
fn remove_launch_variables(command: &mut tokio::process::Command) {
    for name in ah_core::agent_paths::ACP_AGENT_FORBIDDEN_ENV_KEYS {
        command.env_remove(name);
    }
    for name in CURSOR_CREDENTIAL_ENV {
        command.env_remove(name);
    }
}

/// Give a probe that runs Cursor CLI the check's own environment: none of
/// the variables [`probe_command`] removes. A command runs Cursor CLI when
/// its program has Cursor CLI's name, or when it is a package runner whose
/// package has ([`cursor_cli_prefix`]). Any other command is left as it is.
///
/// Every bounded `--version` probe goes through here
/// ([`crate::installed_version::bounded_probe_output`]): an ACP adapter's
/// version, an installed program's version, the check's own probe.
pub(crate) fn clean_probe_of_cursor_cli(command: &mut tokio::process::Command) {
    if runs_cursor_cli(command.as_std()) {
        remove_launch_variables(command);
    }
}

/// [`clean_probe_of_cursor_cli`] for a probe of the program `binary` whose
/// command starts it through an interpreter (an npm shim started as
/// `node <entry>`, [`crate::binary_resolver::agent_command`]): decided on
/// `binary`'s own name, not on the interpreter's.
pub(crate) fn clean_probe_of_program_named(command: &mut tokio::process::Command, binary: &Path) {
    if names_cursor_cli(binary) {
        remove_launch_variables(command);
    }
}

/// Whether `command` runs Cursor CLI, by [`cursor_cli_prefix`].
fn runs_cursor_cli(command: &std::process::Command) -> bool {
    let launch = AcpLaunchCommand {
        binary: PathBuf::from(command.get_program()),
        args: command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect(),
    };
    cursor_cli_prefix(&launch).is_some()
}

/// `binary` as an absolute path, so that the program asked is the program
/// started, whatever directory or `PATH` the launch later starts it with: a
/// relative path from this process's directory, a bare name from this
/// process's `PATH`. A bare name found nowhere stays as it is: the check
/// refuses it ([`ensure_program_is_cursor_cli`]).
#[cfg_attr(not(feature = "cursor-cli"), allow(dead_code))]
pub(crate) fn absolute_program(binary: String) -> String {
    let path = Path::new(&binary);
    if path.is_absolute() {
        return binary;
    }
    let found = if path.components().count() > 1 {
        std::path::absolute(path).ok()
    } else {
        which::which(path).ok()
    };
    match found {
        Some(found) => found.display().to_string(),
        None => binary,
    }
}

/// What a program printed for `--version`, read as Cursor CLI's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CursorAnswer {
    /// Cursor CLI.
    Cursor,
    /// Another answer: the first line printed, quoted and cut to
    /// [`ANSWER_SHOWN`] characters, or `nothing`.
    Other(String),
}

/// Read a `--version` output. Cursor CLI's answer has a line that is its
/// version, `YYYY.MM.DD-<commit>` (older builds put `cursor-agent version `
/// in front of it). Output without such a line is another program's, even
/// when a version of that shape appears somewhere inside a longer line.
pub(crate) fn read_answer(output: &str) -> CursorAnswer {
    for line in output.lines().map(str::trim) {
        let version = line.strip_prefix("cursor-agent version ").unwrap_or(line);
        if is_cursor_version(version) {
            return CursorAnswer::Cursor;
        }
    }
    match output.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) if line.chars().count() > ANSWER_SHOWN => {
            let cut: String = line.chars().take(ANSWER_SHOWN).collect();
            CursorAnswer::Other(format!("{cut:?}…"))
        }
        Some(line) => CursorAnswer::Other(format!("{line:?}")),
        None => CursorAnswer::Other("nothing".to_string()),
    }
}

/// The most characters of another program's answer that a refusal shows.
const ANSWER_SHOWN: usize = 120;

/// `YYYY.MM.DD-<commit>`, the commit in lowercase hexadecimal.
fn is_cursor_version(text: &str) -> bool {
    let Some((date, commit)) = text.split_once('-') else {
        return false;
    };
    let digits =
        |part: &str, len: usize| part.len() == len && part.bytes().all(|b| b.is_ascii_digit());
    let mut parts = date.split('.');
    let date_ok = matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(year), Some(month), Some(day), None)
            if digits(year, 4) && digits(month, 2) && digits(day, 2)
    );
    date_ok && !commit.is_empty() && commit.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether Agent Harbor's ACP bridge takes a program of this file name for
/// Cursor CLI: `cursor-agent`, or a name whose stem is `cursor-cli` (its ACP
/// agent table), after `.exe` or `.cmd` (`ah-cli`
/// `remote_llm_proxy::acp_bridge::agent_named`). In any case: a file system
/// that ignores case reaches the same program by `Cursor-Agent`.
pub fn names_cursor_cli(binary: &Path) -> bool {
    file_stem(binary).is_some_and(|name| is_cursor_cli_name(&name))
}

/// [`names_cursor_cli`] for a name already stripped of `.exe` or `.cmd`.
fn is_cursor_cli_name(name: &str) -> bool {
    // A file system that ignores case reaches the same file by any case.
    let name = name.to_ascii_lowercase();
    name == "cursor-agent"
        || Path::new(&name).file_stem().and_then(OsStr::to_str) == Some("cursor-cli")
}

/// The npm package runners whose ACP commands Agent Harbor's ACP bridge maps
/// to an agent by the package they run (`npx cursor-agent acp`), with the
/// subcommand some of them need first. The parse below follows the bridge's
/// (`ah-cli` `remote_llm_proxy::acp_bridge::package_runner_target`), so the
/// check asks exactly the commands the bridge serves as Cursor CLI.
const PACKAGE_RUNNERS: [(&str, Option<&str>); 7] = [
    ("npx", None),
    ("bunx", None),
    ("pnpx", None),
    ("pnpm", Some("dlx")),
    ("yarn", Some("dlx")),
    ("npm", Some("exec")),
    ("bun", Some("x")),
];

/// Runner options whose value is the next argument.
const RUNNER_OPTIONS_WITH_VALUE: [&str; 2] = ["-p", "--package"];

/// Runner options that run a shell string: such a command names no agent.
const RUNNER_SHELL_OPTIONS: [&str; 2] = ["-c", "--call"];

/// The arguments that, after the program, run Cursor CLI in an ACP command:
/// none for a program named `cursor-agent` or `cursor-cli`; for a package
/// runner whose package is `cursor-agent` or `cursor-cli`, the arguments
/// through the package's command (`npx -y cursor-agent@latest acp` is asked
/// `npx -y cursor-agent@latest --version`). `None`: the command does not run
/// Cursor CLI.
pub(crate) fn cursor_cli_prefix(command: &AcpLaunchCommand) -> Option<&[String]> {
    if names_cursor_cli(&command.binary) {
        return Some(&[]);
    }
    let (end, package) = runner_package(&file_stem(&command.binary)?, &command.args)?;
    is_cursor_cli_name(&package).then(|| &command.args[..end])
}

/// The package a runner invocation runs, and how many of `args` reach
/// through its command (all of them when only `-p`/`--package` names it).
fn runner_package(program: &str, args: &[String]) -> Option<(usize, String)> {
    let (_, subcommand) = PACKAGE_RUNNERS.iter().find(|(runner, _)| *runner == program)?;
    let mut rest = args.iter().enumerate();
    if let Some(subcommand) = subcommand {
        let (_, first) = rest.find(|(_, arg)| !arg.starts_with('-'))?;
        if first != subcommand && !(program == "npm" && first == "x") {
            return None;
        }
    }
    let mut package = None;
    while let Some((index, arg)) = rest.next() {
        if arg == "--" {
            continue;
        }
        let option = arg.split_once('=').map_or(arg.as_str(), |(option, _)| option);
        if RUNNER_SHELL_OPTIONS.contains(&option) {
            return None;
        }
        if let Some((option, value)) = arg.split_once('=') {
            if option == "--package" {
                package = Some(value.to_string());
            }
            if option.starts_with('-') {
                continue;
            }
        }
        if RUNNER_OPTIONS_WITH_VALUE.contains(&arg.as_str()) {
            let (_, value) = rest.next()?;
            if arg == "-p" || arg == "--package" {
                package = Some(value.clone());
            }
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        return Some((index + 1, package_name(arg)));
    }
    package.map(|package| (args.len(), package_name(&package)))
}

/// The bare name of an npm package spec, without scope or version.
fn package_name(spec: &str) -> String {
    let unscoped = match spec.strip_prefix('@') {
        Some(scoped) => scoped.split_once('/').map_or(scoped, |(_, name)| name),
        None => spec,
    };
    let name = unscoped.split_once('@').map_or(unscoped, |(name, _)| name);
    file_stem(Path::new(name)).unwrap_or_else(|| name.to_string())
}

/// A file name without `.exe` or `.cmd`, in any case.
fn file_stem(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    let stem = [".exe", ".cmd"]
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
        .map_or(name, |suffix| &name[..name.len() - suffix.len()]);
    (!stem.is_empty()).then(|| stem.to_string())
}

/// Refuse unless the program `binary` answers as Cursor CLI when asked for
/// its `--version`, asked as the launch described by `context` would start
/// it.
/// On success, the program that answered: a bare name resolved on the
/// context's `PATH`, anything else as given. Start that program, so that the
/// program asked is the program started.
///
/// The probe runs with none of Cursor's credentials or endpoints, nor a
/// server's secrets, in its environment and with no other argument, so a
/// program that does not answer as Cursor CLI is handed nothing of the
/// launch. It is
/// bounded, and asked afresh: no kept answer decides it.
///
/// - Cursor CLI's answer: `Ok`.
/// - Any other answer, or no answer: an error that names the program's path
///   (quoted), the start of what it answered and how to name Cursor CLI
///   instead. The program was not started as Cursor CLI.
/// - A probe that fails or times out: an error that names the program's path
///   and says it could not be confirmed as Cursor CLI.
/// - A bare name found nowhere on the context's `PATH`:
///   `AgentError::AgentNotFound`, also when a wrapper might find it.
/// - No file at a path: `Ok`, because nothing can receive anything; the
///   launch's own attempt to start it fails and names the binary.
/// - No wrapper program: refused as not confirmed.
///
/// Call it before anything of a Cursor CLI launch reaches the program. The
/// places that do are listed in the Cursor CLI spec.
#[must_use = "start the program that answered, not the name that was asked"]
pub async fn ensure_program_is_cursor_cli(
    binary: &str,
    context: &ProbeContext<'_>,
) -> AgentResult<String> {
    ensure_answers_as_cursor_cli(binary, &[], context).await
}

/// [`ensure_program_is_cursor_cli`] for an ACP command that runs Cursor CLI
/// ([`cursor_cli_prefix`]), found and run as its spawn finds and runs it:
/// on the launch's `PATH`, in its working directory, without the variables
/// it removes (`context`). On success the program that answered (the
/// command's program, or the package runner that ran Cursor CLI), for the
/// spawn to start; any other command: `Ok(None)`.
pub(crate) async fn ensure_acp_command_is_cursor_cli(
    command: &AcpLaunchCommand,
    context: &ProbeContext<'_>,
) -> AgentResult<Option<String>> {
    match cursor_cli_prefix(command) {
        Some(prefix) => {
            ensure_answers_as_cursor_cli(&command.binary.to_string_lossy(), prefix, context)
                .await
                .map(Some)
        }
        None => Ok(None),
    }
}

async fn ensure_answers_as_cursor_cli(
    binary: &str,
    prefix: &[String],
    context: &ProbeContext<'_>,
) -> AgentResult<String> {
    use ah_proc_contain::bounded_output::BoundedOutputError;

    let program = resolved(binary, context);
    // A wrapper would look a bare name up itself, and the start could find
    // another program by it: only a path is asked through a wrapper.
    if !context.wrapper.is_empty() && Path::new(&program).components().count() <= 1 {
        return Err(AgentError::AgentNotFound(format!("{program:?}")));
    }
    let arguments = probe_arguments(&program, prefix);
    let command = probe_command(&program, &arguments, context);
    // A package runner may first fetch the package.
    let limit = if prefix.is_empty() {
        crate::installed_version::VERSION_PROBE_TIMEOUT
    } else {
        RUNNER_PROBE_TIMEOUT
    };
    // Not through the version-probe cache: a kept answer belongs to a file,
    // and for a package runner not even to the package it runs.
    let probed = crate::installed_version::bounded_probe_output(command, limit).await;
    // Quoted: a path may hold anything, a line break included.
    let shown = format!(
        "{:?}",
        std::iter::once(program.as_str())
            .chain(prefix.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let answer = match probed {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if stdout.trim().is_empty() {
                read_answer(&String::from_utf8_lossy(&output.stderr))
            } else {
                read_answer(&stdout)
            }
        }
        // Not found: the program, when it is started directly. A missing
        // wrapper is a failed probe below.
        Err(BoundedOutputError::Spawn(error))
            if error.kind() == std::io::ErrorKind::NotFound && context.wrapper.is_empty() =>
        {
            if Path::new(&program).components().count() > 1 {
                return Ok(program);
            }
            // A bare name found on no `PATH` entry: the launch might find it
            // on a `PATH` of its own, so it is not let through.
            return Err(AgentError::AgentNotFound(format!("{program:?}")));
        }
        // Through a wrapper that changes the user, the timeout's kill may not
        // reach the question: say only what is known.
        Err(BoundedOutputError::TimedOut(limit)) if !context.wrapper.is_empty() => {
            return Err(AgentError::ConfigurationError(format!(
                "{shown} could not be confirmed as Cursor CLI: asked for its version through \
                 {:?}, it did not answer within {}s, and that question may still be running. \
                 Agent Harbor did not start it as Cursor CLI and passed it no Cursor \
                 credential. {WAY_OUT}",
                context.wrapper[0],
                limit.as_secs_f64()
            )));
        }
        Err(BoundedOutputError::OutputTooLarge(limit)) if !context.wrapper.is_empty() => {
            return Err(AgentError::ConfigurationError(format!(
                "{shown} could not be confirmed as Cursor CLI: asked for its version through \
                 {:?}, it printed more than {limit} bytes, and that question may still be \
                 running. Agent Harbor did not start it as Cursor CLI and passed it no Cursor \
                 credential. {WAY_OUT}",
                context.wrapper[0]
            )));
        }
        Err(error) => {
            return Err(AgentError::ConfigurationError(format!(
                "{shown} could not be confirmed as Cursor CLI: asking for its version failed \
                 ({error}). Agent Harbor did not start it as Cursor CLI and passed it no Cursor \
                 credential. {WAY_OUT}"
            )));
        }
    };
    match answer {
        CursorAnswer::Cursor => Ok(program),
        CursorAnswer::Other(answered) => Err(AgentError::ConfigurationError(format!(
            "{shown} does not answer as Cursor CLI: asked for its version, it answered \
             {answered}. Agent Harbor did not start it as Cursor CLI and passed it no Cursor \
             credential. {WAY_OUT}"
        ))),
    }
}

/// How to name Cursor CLI instead, the end of every refusal.
const WAY_OUT: &str = "Name Cursor CLI's own `cursor-agent` instead: in AH_CURSOR_BINARY, in \
                       the ACP command, or first on PATH.";

/// How long a package runner may take to answer, fetching the package first.
const RUNNER_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The probe's arguments after `program`: `prefix`, then `--version`.
/// `npm exec` reads options after the package as its own until `--`, so
/// `npm` gets `--` before `--version` when `prefix` has none.
fn probe_arguments(program: &str, prefix: &[String]) -> Vec<String> {
    let mut arguments = prefix.to_vec();
    let npm = file_stem(Path::new(program)).as_deref() == Some("npm");
    if npm && !prefix.iter().any(|arg| arg == "--") {
        arguments.push("--".to_string());
    }
    arguments.push("--version".to_string());
    arguments
}

/// `binary` as the launch will start it: a bare name found on the launch's
/// `PATH`, else on this process's (relative entries from the launch's working
/// directory); a path, or a name found nowhere, as given (the probe runs in
/// the launch's working directory, so a relative path means what it means to
/// the spawn).
fn resolved(binary: &str, context: &ProbeContext<'_>) -> String {
    if Path::new(binary).components().count() > 1 {
        return binary.to_string();
    }
    let search = context.path.map(OsStr::to_os_string).or_else(|| std::env::var_os("PATH"));
    let cwd = context
        .working_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    which::which_in(binary, search, cwd)
        .map_or_else(|_| binary.to_string(), |path| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn cursor_clis_own_answers_are_cursor_cli() {
        for output in [
            "2026.12.10-bbb5732\n",
            "cursor-agent version 2025.09.18-39624ef",
            "\n  2025.10.02-bd871ac  \n",
        ] {
            assert_eq!(read_answer(output), CursorAnswer::Cursor, "{output:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn another_programs_answer_is_not_cursor_clis() {
        assert_eq!(
            read_answer("grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]\n"),
            CursorAnswer::Other(
                "\"grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]\"".to_string()
            )
        );
        // A version of Cursor's shape inside a longer line is not the answer.
        assert!(matches!(
            read_answer("other-tool 2026.12.10-bbb5732"),
            CursorAnswer::Other(_)
        ));
        assert!(matches!(
            read_answer("2026.12.10-BBB5732"),
            CursorAnswer::Other(_)
        ));
        assert!(matches!(
            read_answer("2026.12.1-bbb5732"),
            CursorAnswer::Other(_)
        ));
        assert!(matches!(
            read_answer("2026.12.10.1-bbb5732"),
            CursorAnswer::Other(_)
        ));
        assert!(matches!(read_answer("2026.12.10-"), CursorAnswer::Other(_)));
        assert_eq!(
            read_answer(" \n"),
            CursorAnswer::Other("nothing".to_string())
        );
        // A long answer is cut; what is shown is quoted, a line break escaped.
        let long = format!("{}\n", "x".repeat(ANSWER_SHOWN * 4));
        assert_eq!(
            read_answer(&long),
            CursorAnswer::Other(format!("{:?}…", "x".repeat(ANSWER_SHOWN)))
        );
        assert_eq!(
            read_answer("a\rb"),
            CursorAnswer::Other("\"a\\rb\"".to_string())
        );
    }

    /// No file at a path: nothing can receive anything, and the launch's own
    /// attempt to start it names the path. A bare name found on no `PATH`
    /// entry is refused: the launch might find it on a `PATH` of its own.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_missing_program() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("cursor-agent");
        ensure_program_is_cursor_cli(&missing.to_string_lossy(), &ProbeContext::default())
            .await
            .expect("a missing path is left to the launch");
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).expect("empty dir");
        let error = ensure_answers_as_cursor_cli(
            "cursor-agent",
            &[],
            &ProbeContext {
                path: Some(empty.as_os_str()),
                ..ProbeContext::default()
            },
        )
        .await
        .expect_err("a bare name found nowhere is refused");
        assert!(matches!(error, AgentError::AgentNotFound(_)), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_acp_commands_that_run_cursor_cli() {
        let prefix = |line: &str| {
            let command = AcpLaunchCommand::from_command_string(line).expect("parses");
            cursor_cli_prefix(&command).map(<[String]>::to_vec)
        };
        let none: Vec<String> = Vec::new();
        assert_eq!(prefix("cursor-agent acp"), Some(none.clone()));
        assert_eq!(prefix("/opt/x/cursor-cli acp"), Some(none));
        assert_eq!(
            prefix("npx -y cursor-agent@latest acp"),
            Some(vec!["-y".to_string(), "cursor-agent@latest".to_string()])
        );
        assert_eq!(
            prefix("npx cursor-cli.js acp"),
            Some(vec!["cursor-cli.js".to_string()])
        );
        assert_eq!(
            prefix("npm exec cursor-agent acp"),
            Some(vec!["exec".to_string(), "cursor-agent".to_string()])
        );
        assert_eq!(
            prefix("npx -p cursor-agent cursor-agent acp"),
            Some(vec![
                "-p".to_string(),
                "cursor-agent".to_string(),
                "cursor-agent".to_string()
            ])
        );
        assert_eq!(
            prefix("pnpm dlx @scope/cursor-agent acp"),
            Some(vec!["dlx".to_string(), "@scope/cursor-agent".to_string()])
        );
        for line in [
            "grok agent stdio",
            "goose acp",
            "env cursor-agent acp",
            "npx other-acp",
            "npx some-acp --backend cursor-agent",
            "cursor-agent.sh acp",
            "npx -p cursor-agent agent acp",
            "npm exec -c 'cursor-agent acp'",
            "npm install cursor-agent",
        ] {
            assert_eq!(prefix(line), None, "{line}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_names_agent_harbor_takes_for_cursor_cli() {
        for name in [
            "cursor-agent",
            "/opt/x/cursor-agent",
            "cursor-agent.exe",
            "cursor-agent.cmd",
            "Cursor-Agent",
            "CURSOR-AGENT.CMD",
            "cursor-cli",
            "cursor-cli.js",
        ] {
            assert!(names_cursor_cli(Path::new(name)), "{name}");
        }
        for name in [
            "grok",
            "agent",
            "cursor",
            "cursor-agent.sh",
            "claude-code-acp",
            "my-cursor-agent",
        ] {
            assert!(!names_cursor_cli(Path::new(name)), "{name}");
        }
    }

    /// A path keeps meaning the file it named when the launch later starts
    /// it from another directory.
    #[test]
    #[serial_test::parallel(env)]
    fn a_relative_program_is_made_absolute_from_this_directory() {
        let here = std::env::current_dir().expect("current directory");
        let made = absolute_program("./bin/cursor-agent".to_string());
        assert!(Path::new(&made).is_absolute(), "{made}");
        assert!(Path::new(&made).starts_with(&here), "{made}");
        assert!(made.ends_with("cursor-agent"), "{made}");
        let absolute = here.join("cursor").join("cursor-agent").display().to_string();
        assert_eq!(absolute_program(absolute.clone()), absolute);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn npm_is_told_where_its_own_options_end() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(
            probe_arguments("npm", &args(&["exec", "cursor-agent"])),
            args(&["exec", "cursor-agent", "--", "--version"])
        );
        assert_eq!(
            probe_arguments("/usr/bin/npm", &args(&["exec", "--", "cursor-agent"])),
            args(&["exec", "--", "cursor-agent", "--version"])
        );
        assert_eq!(
            probe_arguments("npx", &args(&["-y", "cursor-agent"])),
            args(&["-y", "cursor-agent", "--version"])
        );
        assert_eq!(probe_arguments("cursor-agent", &[]), args(&["--version"]));
    }
}
