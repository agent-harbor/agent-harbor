// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interpreter selection for the user-configured `build-command`.
//!
//! A Session Starting Point's `build-command` (see
//! `specs/Public/Session-Starting-Points.md` and
//! [`ah_config_types::StartingPointConfig::build_command`]) is a single
//! *string*, not an argv vector, so something has to interpret it. This module
//! owns that decision and is the single place it is made.
//!
//! # The contract
//!
//! | Host      | Interpreter                     |
//! | --------- | ------------------------------- |
//! | Unix      | `sh -c <command>`               |
//! | Windows   | `%ComSpec% /C <command>` (i.e. `cmd.exe /C`) |
//!
//! In other words: **the platform's native command interpreter**, chosen from
//! `cfg!(windows)` alone. This mirrors the convention the rest of the codebase
//! already documents for user-supplied command strings — see
//! [`ah_config_types::branch::CommandHook::Shell`] ("interpreted by the
//! platform shell (`sh -c` / `cmd /C`)") — and it matches what
//! `ah-workspace-delta`'s build runner has always done.
//!
//! ## Why not "prefer `sh` if it happens to be installed"
//!
//! Probing `PATH` for `sh` on Windows and only falling back to `cmd.exe` when
//! it is missing would make the *same* repository configuration behave
//! differently on two Windows machines depending on whether Git-for-Windows /
//! MSYS happens to be installed, and differently again depending on `PATH`
//! ordering. A `build-command` written for `cmd` would silently be handed to
//! `sh` on a developer box that has Git Bash, and vice versa. That is precisely
//! the class of "works on my machine" defect this module exists to remove, so
//! the platform default is derived from the target alone and never from a
//! `PATH` probe.
//!
//! `%ComSpec%` is guaranteed to be present on Windows (it is set by the system
//! for every process), and `cmd.exe` ships with the OS, so the Windows default
//! can never fail with a "program not found" error the way `sh` can.
//!
//! # Escape hatch
//!
//! A cross-platform project whose `build-command` is genuinely POSIX shell
//! script (`make -j$(nproc)`, `[ -f x ] && ...`) still needs a way to run it on
//! Windows. Two environment variables provide that, explicitly and
//! deterministically — no guessing, no sniffing of the program name:
//!
//! - [`BUILD_SHELL_ENV`] (`AH_BUILD_COMMAND_SHELL`) — the interpreter program.
//!   May contain spaces (e.g. `C:\Program Files\Git\bin\sh.exe`); it is used
//!   verbatim as the program name, never re-parsed as a command line.
//! - [`BUILD_SHELL_FLAG_ENV`] (`AH_BUILD_COMMAND_SHELL_FLAG`) — the single flag
//!   that introduces the script. Defaults to `-c`, which is what `sh`, `bash`,
//!   `zsh`, and `dash` use; set it to `/C` for `cmd.exe` or `-Command` for
//!   PowerShell.
//!
//! Either variable may be set on its own. Both are read once per build
//! invocation.

use std::ffi::{OsStr, OsString};
use std::process::Command;

/// Environment variable naming the interpreter used to run a `build-command`.
///
/// See the [module documentation](self#escape-hatch).
pub const BUILD_SHELL_ENV: &str = "AH_BUILD_COMMAND_SHELL";

/// Environment variable naming the flag that introduces the script for the
/// interpreter selected by [`BUILD_SHELL_ENV`].
///
/// See the [module documentation](self#escape-hatch).
pub const BUILD_SHELL_FLAG_ENV: &str = "AH_BUILD_COMMAND_SHELL_FLAG";

/// The POSIX command interpreter and its "run this string" flag.
const POSIX_SHELL: &str = "sh";
/// The flag POSIX shells use to introduce an inline script.
const POSIX_SHELL_FLAG: &str = "-c";
/// Fallback Windows interpreter when `%ComSpec%` is unset or empty.
///
/// Windows always sets `ComSpec`, but a caller that scrubbed the environment
/// (an agent sandbox, a service harness) may not have, so the well-known name
/// is used rather than failing.
const WINDOWS_SHELL: &str = "cmd.exe";
/// The flag `cmd.exe` uses to run a command line and then exit.
const WINDOWS_SHELL_FLAG: &str = "/C";

/// Which platform's native interpreter convention to apply.
///
/// This is an explicit parameter rather than a `#[cfg]` so the Windows
/// contract can be unit-tested from a Unix CI host and vice versa. A rule that
/// only one platform's CI can check is a rule that silently rots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellPlatform {
    /// `sh -c <command>`.
    Posix,
    /// `%ComSpec% /C <command>`.
    Windows,
}

impl ShellPlatform {
    /// The convention for the host this binary was compiled for.
    pub fn host() -> Self {
        if cfg!(windows) {
            ShellPlatform::Windows
        } else {
            ShellPlatform::Posix
        }
    }
}

/// How the selected interpreter parses the command line it is handed.
///
/// This is not cosmetic. `std::process::Command::arg` escapes every argument
/// per the `CommandLineToArgvW` convention — spaces force surrounding quotes
/// and an embedded `"` becomes `\"`. **`cmd.exe` does not use
/// `CommandLineToArgvW`**; it treats `\` as an ordinary character, so a
/// `build-command` such as
///
/// ```text
/// echo built>>"C:\build\out.txt"
/// ```
///
/// reaches `cmd.exe` as `echo built>>\"C:\build\out.txt\"` and fails with
/// *"The filename, directory name, or volume label syntax is incorrect"* —
/// the redirection target now begins with a literal backslash. `std` documents
/// [`raw_arg`](std::os::windows::process::CommandExt::raw_arg) as the escape
/// hatch for exactly this case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellQuoting {
    /// The interpreter follows `CommandLineToArgvW` rules (every POSIX shell,
    /// PowerShell, and every Unix program), so `Command::arg`'s quoting is
    /// correct and necessary.
    Standard,
    /// `cmd.exe` rules: the command line after `/C` is taken essentially
    /// verbatim, so the flag and script must be appended without re-escaping.
    CmdRaw,
}

/// Where the selected interpreter came from, used to phrase diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildShellOrigin {
    /// Derived from the compile target — nothing was overridden.
    PlatformDefault,
    /// At least one of [`BUILD_SHELL_ENV`] / [`BUILD_SHELL_FLAG_ENV`] was set.
    Overridden,
}

/// A resolved interpreter for a user-supplied `build-command` string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildShell {
    program: OsString,
    flag: OsString,
    origin: BuildShellOrigin,
    quoting: ShellQuoting,
}

impl BuildShell {
    /// Resolve the interpreter for this host, honouring the environment
    /// overrides described in the [module documentation](self#escape-hatch).
    pub fn resolve() -> Self {
        Self::resolve_with(
            ShellPlatform::host(),
            std::env::var_os(BUILD_SHELL_ENV).as_deref(),
            std::env::var_os(BUILD_SHELL_FLAG_ENV).as_deref(),
            std::env::var_os("ComSpec").as_deref(),
        )
    }

    /// Pure resolution core: every input is passed in, so the full decision
    /// table is testable on any host without mutating process environment.
    ///
    /// Empty values are treated as unset. That matters because a scrubbed or
    /// partially-populated environment commonly yields `""` rather than an
    /// absent variable, and spawning `""` would fail with an opaque OS error.
    pub fn resolve_with(
        platform: ShellPlatform,
        shell_override: Option<&OsStr>,
        flag_override: Option<&OsStr>,
        com_spec: Option<&OsStr>,
    ) -> Self {
        let shell_override = non_empty(shell_override);
        let flag_override = non_empty(flag_override);
        let origin = if shell_override.is_some() || flag_override.is_some() {
            BuildShellOrigin::Overridden
        } else {
            BuildShellOrigin::PlatformDefault
        };

        // The default flag pairs with the default program. An override of only
        // the program keeps the POSIX `-c` convention (the overwhelmingly
        // common reason to override on Windows is "use my POSIX shell"); an
        // override of only the flag keeps the platform's program.
        let (default_program, default_flag): (OsString, &str) = match platform {
            ShellPlatform::Posix => (OsString::from(POSIX_SHELL), POSIX_SHELL_FLAG),
            ShellPlatform::Windows => (
                non_empty(com_spec)
                    .map_or_else(|| OsString::from(WINDOWS_SHELL), OsStr::to_os_string),
                WINDOWS_SHELL_FLAG,
            ),
        };

        let program = shell_override.map_or(default_program, OsStr::to_os_string);
        let flag = match flag_override {
            Some(flag) => flag.to_os_string(),
            // An overridden program is assumed to take the POSIX `-c`; the
            // platform default keeps its own flag.
            None if origin == BuildShellOrigin::Overridden => OsString::from(POSIX_SHELL_FLAG),
            None => OsString::from(default_flag),
        };

        // `cmd.exe` command-line quoting applies exactly when the program is
        // still the Windows platform default. An explicitly named interpreter
        // is assumed to follow the ordinary `CommandLineToArgvW` convention —
        // which is true of every reason anyone has to set the override (a
        // POSIX shell, PowerShell). Overriding only the *flag* leaves the
        // program as `%ComSpec%`, so `cmd.exe` quoting is retained.
        let quoting = match (platform, shell_override) {
            (ShellPlatform::Windows, None) => ShellQuoting::CmdRaw,
            _ => ShellQuoting::Standard,
        };

        Self {
            program,
            flag,
            origin,
            quoting,
        }
    }

    /// The interpreter program that will be spawned.
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// The flag passed before the command string.
    pub fn flag(&self) -> &OsStr {
        &self.flag
    }

    /// Whether this selection came from the environment or the compile target.
    pub fn origin(&self) -> BuildShellOrigin {
        self.origin
    }

    /// The command-line convention this interpreter parses. See
    /// [`ShellQuoting`].
    pub fn quoting(&self) -> ShellQuoting {
        self.quoting
    }

    /// Build the [`Command`] that runs `script` under this interpreter.
    ///
    /// The script is passed as a *single* argument after the flag; it is never
    /// split or reinterpreted by Agent Harbor. Whether it is re-escaped on the
    /// way to the child depends on [`ShellQuoting`] — see that type for why
    /// `cmd.exe` must not be escaped.
    pub fn command(&self, script: &str) -> Command {
        let mut command = Command::new(&self.program);
        match self.quoting {
            ShellQuoting::Standard => {
                command.arg(&self.flag).arg(script);
            }
            ShellQuoting::CmdRaw => {
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt as _;
                    command.raw_arg(&self.flag);
                    command.raw_arg(script);
                }
                // `CmdRaw` is only ever resolved for `ShellPlatform::Windows`,
                // which is never the host on a non-Windows build. The unit
                // tests still construct it there to assert the decision table,
                // so fall back to ordinary quoting rather than panicking.
                #[cfg(not(windows))]
                {
                    command.arg(&self.flag).arg(script);
                }
            }
        }
        command
    }

    /// A short human-readable rendering of the invocation, for error messages:
    /// `` `cmd.exe /C` ``.
    pub fn describe(&self) -> String {
        format!(
            "`{} {}`",
            self.program.to_string_lossy(),
            self.flag.to_string_lossy()
        )
    }

    /// Actionable follow-up text appended to build-command failures, so a user
    /// who did not expect this interpreter learns which one ran and how to
    /// change it — instead of staring at a bare `sh: not found` or a
    /// cmd-flavoured syntax error.
    pub fn hint(&self) -> String {
        match self.origin {
            BuildShellOrigin::PlatformDefault => format!(
                "`build-command` runs under the platform's native command interpreter \
                 -- `sh -c` on Unix, `%ComSpec% /C` on Windows. On this host that is \
                 {}. If the command needs a different interpreter (for example a \
                 POSIX shell for a `make -j$(nproc)`-style command on Windows), set \
                 {BUILD_SHELL_ENV} to that interpreter's path, and \
                 {BUILD_SHELL_FLAG_ENV} to the flag that introduces the script \
                 (default `-c`).",
                self.describe()
            ),
            BuildShellOrigin::Overridden => format!(
                "`build-command` ran under {} because {BUILD_SHELL_ENV} / \
                 {BUILD_SHELL_FLAG_ENV} are set in the environment. Unset them to \
                 fall back to the platform's native command interpreter (`sh -c` on \
                 Unix, `%ComSpec% /C` on Windows).",
                self.describe()
            ),
        }
    }
}

/// Treat an absent variable and an empty one identically.
fn non_empty(value: Option<&OsStr>) -> Option<&OsStr> {
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Unix default is `sh -c`, and `%ComSpec%` is irrelevant there — a
    /// stray `ComSpec` in the environment (Wine, a CI image that exports it,
    /// a test that set it) must not change how a POSIX host runs builds.
    #[test]
    fn posix_default_is_sh_dash_c_and_ignores_com_spec() {
        let shell = BuildShell::resolve_with(
            ShellPlatform::Posix,
            None,
            None,
            Some(OsStr::new(r"C:\Windows\System32\cmd.exe")),
        );
        assert_eq!(shell.program(), OsStr::new("sh"));
        assert_eq!(shell.flag(), OsStr::new("-c"));
        assert_eq!(shell.origin(), BuildShellOrigin::PlatformDefault);
    }

    /// The Windows default is `%ComSpec% /C`. This is the regression guard for
    /// the original defect: the Windows branch must NOT resolve to `sh`, which
    /// only exists on a machine that happens to have MSYS/Git-for-Windows
    /// installed. Asserted on every host, not just Windows.
    #[test]
    fn windows_default_is_com_spec_slash_c_and_never_sh() {
        let shell = BuildShell::resolve_with(
            ShellPlatform::Windows,
            None,
            None,
            Some(OsStr::new(r"C:\Windows\System32\cmd.exe")),
        );
        assert_eq!(
            shell.program(),
            OsStr::new(r"C:\Windows\System32\cmd.exe"),
            "the Windows default must come from %ComSpec%"
        );
        assert_eq!(shell.flag(), OsStr::new("/C"));
        assert_ne!(
            shell.program(),
            OsStr::new("sh"),
            "the Windows default must never depend on an MSYS `sh` being on PATH"
        );
    }

    /// A missing or blank `%ComSpec%` still yields a usable interpreter rather
    /// than an attempt to spawn the empty string.
    #[test]
    fn windows_default_falls_back_to_cmd_exe_when_com_spec_is_absent_or_blank() {
        for com_spec in [None, Some(OsStr::new(""))] {
            let shell = BuildShell::resolve_with(ShellPlatform::Windows, None, None, com_spec);
            assert_eq!(shell.program(), OsStr::new("cmd.exe"));
            assert_eq!(shell.flag(), OsStr::new("/C"));
        }
    }

    /// Overriding only the program keeps the POSIX `-c` convention, which is
    /// what every shell a user would point this at accepts. A path containing
    /// spaces is used verbatim — it is a program name, not a command line.
    #[test]
    fn program_override_uses_posix_flag_and_preserves_spaces() {
        let shell = BuildShell::resolve_with(
            ShellPlatform::Windows,
            Some(OsStr::new(r"C:\Program Files\Git\bin\sh.exe")),
            None,
            Some(OsStr::new(r"C:\Windows\System32\cmd.exe")),
        );
        assert_eq!(
            shell.program(),
            OsStr::new(r"C:\Program Files\Git\bin\sh.exe")
        );
        assert_eq!(shell.flag(), OsStr::new("-c"));
        assert_eq!(shell.origin(), BuildShellOrigin::Overridden);
    }

    /// Both halves can be overridden, e.g. to run the command under PowerShell.
    #[test]
    fn program_and_flag_overrides_are_both_honoured() {
        let shell = BuildShell::resolve_with(
            ShellPlatform::Windows,
            Some(OsStr::new("pwsh")),
            Some(OsStr::new("-Command")),
            None,
        );
        assert_eq!(shell.program(), OsStr::new("pwsh"));
        assert_eq!(shell.flag(), OsStr::new("-Command"));
    }

    /// Overriding only the flag keeps the platform's program.
    #[test]
    fn flag_only_override_keeps_platform_program() {
        let shell =
            BuildShell::resolve_with(ShellPlatform::Posix, None, Some(OsStr::new("-lc")), None);
        assert_eq!(shell.program(), OsStr::new("sh"));
        assert_eq!(shell.flag(), OsStr::new("-lc"));
        assert_eq!(shell.origin(), BuildShellOrigin::Overridden);
    }

    /// Empty overrides are indistinguishable from unset ones: a scrubbed
    /// environment must not make Agent Harbor try to spawn `""`.
    #[test]
    fn empty_overrides_are_treated_as_unset() {
        let shell = BuildShell::resolve_with(
            ShellPlatform::Posix,
            Some(OsStr::new("")),
            Some(OsStr::new("")),
            None,
        );
        assert_eq!(shell.program(), OsStr::new("sh"));
        assert_eq!(shell.flag(), OsStr::new("-c"));
        assert_eq!(shell.origin(), BuildShellOrigin::PlatformDefault);
    }

    /// The command is assembled as exactly two arguments: the flag and the
    /// whole script. Splitting the script would change its meaning.
    #[test]
    fn command_passes_the_script_as_one_argument() {
        let shell = BuildShell::resolve_with(ShellPlatform::Posix, None, None, None);
        let command = shell.command("echo one two && echo three");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            vec![OsStr::new("-c"), OsStr::new("echo one two && echo three")]
        );
        assert_eq!(command.get_program(), OsStr::new("sh"));
    }

    /// Diagnostics name the interpreter that actually ran and, when it was the
    /// platform default, the variables that change it.
    #[test]
    fn hint_names_the_interpreter_and_the_escape_hatch() {
        let default = BuildShell::resolve_with(ShellPlatform::Windows, None, None, None);
        let hint = default.hint();
        assert!(
            hint.contains("cmd.exe /C"),
            "hint should name the shell: {hint}"
        );
        assert!(
            hint.contains(BUILD_SHELL_ENV),
            "hint should name the override: {hint}"
        );

        let overridden =
            BuildShell::resolve_with(ShellPlatform::Windows, Some(OsStr::new("bash")), None, None);
        let hint = overridden.hint();
        assert!(
            hint.contains("bash -c"),
            "hint should name the shell: {hint}"
        );
        assert!(
            hint.contains("Unset them"),
            "an overridden shell should tell the user how to get the default back: {hint}"
        );
    }

    /// `cmd.exe` quoting applies exactly to the Windows platform default, and
    /// never to a POSIX shell or an explicitly named interpreter. Asserted on
    /// every host.
    #[test]
    fn cmd_quoting_applies_only_to_the_windows_platform_default() {
        assert_eq!(
            BuildShell::resolve_with(ShellPlatform::Windows, None, None, None).quoting(),
            ShellQuoting::CmdRaw
        );
        // Overriding only the flag leaves %ComSpec% in place, so cmd.exe still
        // parses the line.
        assert_eq!(
            BuildShell::resolve_with(ShellPlatform::Windows, None, Some(OsStr::new("/K")), None)
                .quoting(),
            ShellQuoting::CmdRaw
        );
        assert_eq!(
            BuildShell::resolve_with(ShellPlatform::Posix, None, None, None).quoting(),
            ShellQuoting::Standard
        );
        assert_eq!(
            BuildShell::resolve_with(ShellPlatform::Windows, Some(OsStr::new("bash")), None, None)
                .quoting(),
            ShellQuoting::Standard
        );
    }

    /// A `build-command` containing double quotes — the ordinary way to write
    /// a path with spaces — must survive the trip to `cmd.exe`.
    ///
    /// `std`'s `Command::arg` escapes an embedded `"` as `\"`, which
    /// `CommandLineToArgvW` understands but `cmd.exe` does not: it sees a
    /// literal backslash and rejects the redirection target with *"The
    /// filename, directory name, or volume label syntax is incorrect"*. The
    /// resolved command line must therefore carry the script verbatim.
    #[cfg(windows)]
    #[test]
    fn windows_command_line_does_not_backslash_escape_the_script() {
        use std::os::windows::ffi::OsStrExt as _;

        let shell = BuildShell::resolve_with(ShellPlatform::Windows, None, None, None);
        let script = r#"echo built>>"C:\build dir\out.txt""#;
        let command = shell.command(script);

        // `get_args` reports the raw argument as stored; the important part is
        // that nothing re-escaped the quotes on the way in.
        let rendered: Vec<String> = command
            .get_args()
            .map(|arg| String::from_utf16_lossy(&arg.encode_wide().collect::<Vec<_>>()))
            .collect();
        assert_eq!(rendered, vec!["/C".to_string(), script.to_string()]);
        assert!(
            !rendered[1].contains(r#"\""#),
            "the script must not be backslash-escaped for cmd.exe: {:?}",
            rendered[1]
        );
    }

    /// The host resolver agrees with the compile target. This is the one
    /// assertion that is necessarily platform-specific.
    #[test]
    fn host_platform_matches_compile_target() {
        if cfg!(windows) {
            assert_eq!(ShellPlatform::host(), ShellPlatform::Windows);
        } else {
            assert_eq!(ShellPlatform::host(), ShellPlatform::Posix);
        }
    }
}
