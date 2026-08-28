// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interpreter selection for configured *command strings*.
//!
//! Several configuration keys hold a single command **string** rather than an
//! argv vector — a Session Starting Point's `build-command` (see
//! `specs/Public/Session-Starting-Points.md` and
//! [`ah_config_types::StartingPointConfig::build_command`]) is the canonical
//! one, and `ah-workspace-delta`'s post-delta build command is another. Something
//! has to interpret such a string. This module owns that decision and is the
//! single place it is made.
//!
//! # The contract
//!
//! | Source                                       | Interpreter                                  |
//! | -------------------------------------------- | -------------------------------------------- |
//! | `command-execution-shell-<os>` (running OS)  | as configured                                |
//! | `command-execution-shell`                    | as configured                                |
//! | built-in default, Unix                       | `sh -c <command>`                            |
//! | built-in default, Windows                    | `%ComSpec% /C <command>` (i.e. `cmd.exe /C`) |
//!
//! The built-in default is **the platform's native command interpreter**, chosen
//! from `cfg!(windows)` alone. This mirrors the convention the rest of the
//! codebase already documents for user-supplied command strings — see
//! [`ah_config_types::branch::CommandHook::Shell`] ("interpreted by the platform
//! shell (`sh -c` / `cmd /C`)").
//!
//! ## Why not "prefer `sh` if it happens to be installed"
//!
//! Probing `PATH` for `sh` on Windows and only falling back to `cmd.exe` when it
//! is missing would make the *same* repository configuration behave differently
//! on two Windows machines depending on whether Git-for-Windows / MSYS happens
//! to be installed, and differently again depending on `PATH` ordering. A
//! `build-command` written for `cmd` would silently be handed to `sh` on a
//! developer box that has Git Bash, and vice versa. That is precisely the class
//! of "works on my machine" defect this module exists to remove, so the platform
//! default is derived from the target alone and never from a `PATH` probe. A
//! project that wants a POSIX shell on Windows says so **in configuration**,
//! where the choice is visible, reviewable, and identical on every machine that
//! checks the repository out.
//!
//! `%ComSpec%` is guaranteed to be present on Windows (it is set by the system
//! for every process), and `cmd.exe` ships with the OS, so the Windows default
//! can never fail with a "program not found" error the way `sh` can.
//!
//! # The configuration surface
//!
//! [`ah_config_types::command_execution`] owns the keys, their accepted OS
//! suffixes, and their value forms. This module consumes the resolved
//! [`CommandExecutionConfig`] and turns it into a spawnable [`Command`].
//!
//! Callers that hold a merged configuration document pass it to
//! [`BuildShell::resolve_with_config`]. Callers that do not — the many library
//! entry points that never load configuration — use [`BuildShell::resolve`],
//! which reads the **same keys** from the process environment
//! (`AH_COMMAND_EXECUTION_SHELL`, `AH_COMMAND_EXECUTION_SHELL_<OS>`). Those are
//! not a second mechanism: they are the spelling config-core's standard
//! environment overlay already gives every top-level key, so a value set there
//! reaches both paths identically.

use ah_config_types::command_execution::{
    COMMAND_EXECUTION_SHELL_KEY, COMMAND_EXECUTION_SHELL_OS_PREFIX, CommandExecutionConfig,
    KNOWN_OS_SUFFIXES, ShellSpec,
};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::process::Command;

/// Environment spelling of [`COMMAND_EXECUTION_SHELL_KEY`], as produced by
/// config-core's `AH_`-prefixed environment overlay.
pub const COMMAND_EXECUTION_SHELL_ENV: &str = "AH_COMMAND_EXECUTION_SHELL";

/// Environment spelling of the `command-execution-shell-<os>` key prefix.
///
/// Appending the upper-cased OS identifier yields the variable name, e.g.
/// `AH_COMMAND_EXECUTION_SHELL_WINDOWS`.
pub const COMMAND_EXECUTION_SHELL_OS_ENV_PREFIX: &str = "AH_COMMAND_EXECUTION_SHELL_";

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
/// This is an explicit parameter rather than a `#[cfg]` so the Windows contract
/// can be unit-tested from a Unix CI host and vice versa. A rule that only one
/// platform's CI can check is a rule that silently rots.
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

/// The host a command string will be interpreted on.
///
/// Two facts travel together and must not be confused:
///
/// - the **interpreter family** ([`ShellPlatform`]), which fixes the built-in
///   default and the command-line quoting rules, and
/// - the **operating-system identifier**, which selects the
///   `command-execution-shell-<os>` key.
///
/// They are not interchangeable: `Posix` is a family spanning `linux`, `macos`,
/// `freebsd`, and more, so a `command-execution-shell-macos` key must apply on
/// macOS and nowhere else. Bundling them here is what lets a test on any host
/// simulate any other, without a Windows CI run silently matching the `-macos`
/// key (or vice versa) just because it read `std::env::consts::OS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellHost {
    platform: ShellPlatform,
    os: &'static str,
}

impl ShellHost {
    /// The host this binary is running on.
    pub fn current() -> Self {
        Self {
            platform: ShellPlatform::host(),
            os: std::env::consts::OS,
        }
    }

    /// An arbitrary host, for tests that need to assert another platform's
    /// contract. `os` must be a [`std::env::consts::OS`] value.
    pub const fn new(platform: ShellPlatform, os: &'static str) -> Self {
        Self { platform, os }
    }

    /// Windows: `%ComSpec% /C`, key suffix `-windows`.
    pub const WINDOWS: Self = Self::new(ShellPlatform::Windows, "windows");
    /// Linux: `sh -c`, key suffix `-linux`.
    pub const LINUX: Self = Self::new(ShellPlatform::Posix, "linux");
    /// macOS: `sh -c`, key suffix `-macos`.
    pub const MACOS: Self = Self::new(ShellPlatform::Posix, "macos");

    /// The interpreter family whose built-in default and quoting rules apply.
    pub fn platform(&self) -> ShellPlatform {
        self.platform
    }

    /// The `std::env::consts::OS` value that selects a per-OS key.
    pub fn os(&self) -> &'static str {
        self.os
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildShellOrigin {
    /// Derived from the compile target — nothing was configured.
    PlatformDefault,
    /// A `command-execution-shell*` key selected it. Carries the key that won,
    /// so a diagnostic can name the exact thing to edit.
    Configured {
        /// The winning configuration key, e.g. `command-execution-shell-windows`.
        key: String,
    },
}

/// A resolved interpreter for a configured command string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildShell {
    program: OsString,
    /// Arguments placed before the script. Usually one flag (`-c`, `/C`), but
    /// PowerShell wants `-NoProfile -Command`, so this is a vector.
    args: Vec<OsString>,
    origin: BuildShellOrigin,
    quoting: ShellQuoting,
}

impl BuildShell {
    /// Resolve the interpreter for this host with **no merged configuration in
    /// hand**, falling back to the environment spelling of the same keys.
    ///
    /// See the [module documentation](self#the-configuration-surface) for why
    /// this is not a separate mechanism.
    pub fn resolve() -> Self {
        Self::resolve_with_config(
            ShellHost::current(),
            &config_from_environment(std::env::vars_os()),
            std::env::var_os("ComSpec").as_deref(),
        )
    }

    /// Resolve the interpreter from an explicit merged configuration.
    ///
    /// Pure: every input is passed in, so the full decision table is testable on
    /// any host without mutating process environment.
    pub fn resolve_with_config(
        host: ShellHost,
        config: &CommandExecutionConfig,
        com_spec: Option<&OsStr>,
    ) -> Self {
        let os = host.os();

        if let Some(argv) = config.shell_for_os(os).and_then(ShellSpec::argv) {
            let (program, args) = argv.split_first().expect("argv() never returns an empty vec");
            let program = OsString::from(*program);
            let quoting = quoting_for_program(&program);
            return Self {
                program,
                args: args.iter().map(OsString::from).collect(),
                origin: BuildShellOrigin::Configured {
                    key: config.key_for_os(os).expect("a resolved shell always has a resolved key"),
                },
                quoting,
            };
        }

        match host.platform() {
            ShellPlatform::Posix => Self {
                program: OsString::from(POSIX_SHELL),
                args: vec![OsString::from(POSIX_SHELL_FLAG)],
                origin: BuildShellOrigin::PlatformDefault,
                quoting: ShellQuoting::Standard,
            },
            ShellPlatform::Windows => Self {
                // `%ComSpec%` is the system's own name for `cmd.exe`; falling
                // back to the bare name keeps a scrubbed environment working.
                program: non_empty(com_spec)
                    .map_or_else(|| OsString::from(WINDOWS_SHELL), OsStr::to_os_string),
                args: vec![OsString::from(WINDOWS_SHELL_FLAG)],
                origin: BuildShellOrigin::PlatformDefault,
                // The Windows default is always `cmd.exe`, whatever path
                // `%ComSpec%` gives it, so it always needs raw quoting.
                quoting: ShellQuoting::CmdRaw,
            },
        }
    }

    /// The interpreter program that will be spawned.
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// The arguments placed before the command string.
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// Whether this selection came from configuration or the compile target.
    pub fn origin(&self) -> &BuildShellOrigin {
        &self.origin
    }

    /// The command-line convention this interpreter parses. See
    /// [`ShellQuoting`].
    pub fn quoting(&self) -> ShellQuoting {
        self.quoting
    }

    /// Build the [`Command`] that runs `script` under this interpreter.
    ///
    /// The script is passed as a *single* argument after the interpreter's own
    /// arguments; it is never split or reinterpreted by Agent Harbor. Whether it
    /// is re-escaped on the way to the child depends on [`ShellQuoting`] — see
    /// that type for why `cmd.exe` must not be escaped.
    pub fn command(&self, script: &str) -> Command {
        let mut command = Command::new(&self.program);
        match self.quoting {
            ShellQuoting::Standard => {
                command.args(&self.args).arg(script);
            }
            ShellQuoting::CmdRaw => {
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt as _;
                    for arg in &self.args {
                        command.raw_arg(arg);
                    }
                    command.raw_arg(script);
                }
                // `CmdRaw` is only ever resolved for `ShellPlatform::Windows` or
                // an explicitly configured `cmd.exe`, neither of which is the
                // host on a non-Windows build. The unit tests still construct it
                // there to assert the decision table, so fall back to ordinary
                // quoting rather than panicking.
                #[cfg(not(windows))]
                {
                    command.args(&self.args).arg(script);
                }
            }
        }
        command
    }

    /// A short human-readable rendering of the invocation, for error messages:
    /// `` `cmd.exe /C` ``.
    pub fn describe(&self) -> String {
        let mut rendered = self.program.to_string_lossy().into_owned();
        for arg in &self.args {
            rendered.push(' ');
            rendered.push_str(&arg.to_string_lossy());
        }
        format!("`{rendered}`")
    }

    /// Actionable follow-up text appended to command failures, so a user who did
    /// not expect this interpreter learns which one ran and how to change it —
    /// instead of staring at a bare `sh: not found` or a cmd-flavoured syntax
    /// error.
    pub fn hint(&self) -> String {
        match &self.origin {
            BuildShellOrigin::PlatformDefault => format!(
                "Configured command strings run under the platform's native command \
                 interpreter -- `sh -c` on Unix, `%ComSpec% /C` on Windows. On this host \
                 that is {}. To run them under a different interpreter (for example a \
                 POSIX shell for a `make -j$(nproc)`-style command on Windows), set the \
                 `{COMMAND_EXECUTION_SHELL_KEY}` configuration key, or \
                 `{COMMAND_EXECUTION_SHELL_OS_PREFIX}<os>` to change it on one operating \
                 system only -- for example \
                 `{COMMAND_EXECUTION_SHELL_OS_PREFIX}windows = [\"C:\\\\Program \
                 Files\\\\Git\\\\bin\\\\sh.exe\", \"-c\"]`.",
                self.describe()
            ),
            BuildShellOrigin::Configured { key } => format!(
                "The command ran under {} because the `{key}` configuration key selects it. \
                 Remove that key to fall back to the platform's native command interpreter \
                 (`sh -c` on Unix, `%ComSpec% /C` on Windows).",
                self.describe()
            ),
        }
    }
}

/// `cmd.exe` quoting applies to any interpreter that *is* `cmd.exe`, however it
/// was named.
///
/// This is deliberately not the same kind of inference the module rejects for
/// *choosing* a shell. Choosing by sniffing the environment makes the same
/// config behave differently on two machines; this only asks how the
/// already-chosen program parses its command line, which is a fixed property of
/// that program. Getting it wrong corrupts every command containing a quote, so
/// it must be answered for a configured `cmd.exe` too, not only the default.
fn quoting_for_program(program: &OsStr) -> ShellQuoting {
    let name = cross_platform_program_basename(program);
    if name.eq_ignore_ascii_case(b"cmd") || name.eq_ignore_ascii_case(b"cmd.exe") {
        ShellQuoting::CmdRaw
    } else {
        ShellQuoting::Standard
    }
}

/// Return the final component of a configured program using either platform's
/// path separator.
///
/// Configuration can select a Windows path while Agent Harbor validates it on
/// Unix, or the reverse, so [`std::path::Path`] would apply the wrong host's
/// separator rules. Inspecting [`OsStr::as_encoded_bytes`] avoids lossy Unicode
/// conversion; both separators and the recognized `cmd` names are ASCII and
/// therefore have the same byte representation in `OsStr`'s encoding.
fn cross_platform_program_basename(program: &OsStr) -> &[u8] {
    program
        .as_encoded_bytes()
        .rsplit(|byte| matches!(byte, b'/' | b'\\'))
        .next()
        .unwrap_or_default()
}

/// Build a [`CommandExecutionConfig`] from the `AH_COMMAND_EXECUTION_SHELL*`
/// environment variables.
///
/// This is the environment *layer* of the same configuration keys, for callers
/// that never load a config file. Only the string (whitespace-separated) value
/// form is expressible in an environment variable; the array form needs a
/// config file.
///
/// Taking the variables as an iterator rather than reading `std::env` directly
/// keeps the mapping testable without mutating process-global state (which is
/// unsound to do from a multi-threaded test binary).
fn config_from_environment<I, K, V>(vars: I) -> CommandExecutionConfig
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    let mut default_shell = None;
    let mut per_os_shell = BTreeMap::new();

    for (key, value) in vars {
        let Some(key) = key.as_ref().to_str() else {
            continue;
        };
        let Some(value) = value.as_ref().to_str() else {
            continue;
        };
        // An empty value is indistinguishable from an unset one: a scrubbed or
        // partially-populated environment commonly yields `""`, and spawning
        // `""` would fail with an opaque OS error.
        if value.trim().is_empty() {
            continue;
        }

        if key == COMMAND_EXECUTION_SHELL_ENV {
            default_shell = Some(ShellSpec::Line(value.to_string()));
        } else if let Some(suffix) = key.strip_prefix(COMMAND_EXECUTION_SHELL_OS_ENV_PREFIX) {
            let os = suffix.to_ascii_lowercase();
            // Unknown suffixes are ignored rather than rejected here: this
            // function inspects the whole process environment, which is not a
            // configuration document the user authored as a unit, and failing a
            // build over an unrelated `AH_COMMAND_EXECUTION_SHELL_FOO` in the
            // ambient environment would be worse than ignoring it. The loud
            // rejection lives where a user's own config document is parsed --
            // `CommandExecutionConfig::from_root_entries`.
            if KNOWN_OS_SUFFIXES.contains(&os.as_str()) {
                per_os_shell.insert(os, ShellSpec::Line(value.to_string()));
            }
        }
    }

    CommandExecutionConfig::new(default_shell, per_os_shell)
}

/// Treat an absent variable and an empty one identically.
fn non_empty(value: Option<&OsStr>) -> Option<&OsStr> {
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_config() -> CommandExecutionConfig {
        CommandExecutionConfig::default()
    }

    fn config(entries: serde_json::Value) -> CommandExecutionConfig {
        CommandExecutionConfig::from_root_entries(entries.as_object().expect("object").clone())
            .expect("valid test config")
    }

    /// The Unix default is `sh -c`, and `%ComSpec%` is irrelevant there — a
    /// stray `ComSpec` in the environment (Wine, a CI image that exports it,
    /// a test that set it) must not change how a POSIX host runs commands.
    #[test]
    fn posix_default_is_sh_dash_c_and_ignores_com_spec() {
        let shell = BuildShell::resolve_with_config(
            ShellHost::LINUX,
            &empty_config(),
            Some(OsStr::new(r"C:\Windows\System32\cmd.exe")),
        );
        assert_eq!(shell.program(), OsStr::new("sh"));
        assert_eq!(shell.args(), [OsString::from("-c")]);
        assert_eq!(shell.origin(), &BuildShellOrigin::PlatformDefault);
    }

    /// The Windows default is `%ComSpec% /C`. This is the regression guard for
    /// the original defect: the Windows branch must NOT resolve to `sh`, which
    /// only exists on a machine that happens to have MSYS/Git-for-Windows
    /// installed. Asserted on every host, not just Windows.
    #[test]
    fn windows_default_is_com_spec_slash_c_and_never_sh() {
        let shell = BuildShell::resolve_with_config(
            ShellHost::WINDOWS,
            &empty_config(),
            Some(OsStr::new(r"C:\Windows\System32\cmd.exe")),
        );
        assert_eq!(
            shell.program(),
            OsStr::new(r"C:\Windows\System32\cmd.exe"),
            "the Windows default must come from %ComSpec%"
        );
        assert_eq!(shell.args(), [OsString::from("/C")]);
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
            let shell =
                BuildShell::resolve_with_config(ShellHost::WINDOWS, &empty_config(), com_spec);
            assert_eq!(shell.program(), OsStr::new("cmd.exe"));
            assert_eq!(shell.args(), [OsString::from("/C")]);
        }
    }

    /// The whole point of the feature: a repository can name a POSIX shell for
    /// Windows and have its `make -j$(nproc)`-style command run there, without
    /// changing what any other platform does.
    #[test]
    fn per_os_key_selects_the_interpreter_on_that_os_only() {
        let config = config(serde_json::json!({
            "command-execution-shell-windows": ["C:\\Program Files\\Git\\bin\\sh.exe", "-c"],
        }));

        let windows = BuildShell::resolve_with_config(
            ShellHost::WINDOWS,
            &config,
            Some(OsStr::new(r"C:\Windows\System32\cmd.exe")),
        );
        assert_eq!(
            windows.program(),
            OsStr::new(r"C:\Program Files\Git\bin\sh.exe"),
            "a path with spaces must survive verbatim"
        );
        assert_eq!(windows.args(), [OsString::from("-c")]);
        assert_eq!(
            windows.origin(),
            &BuildShellOrigin::Configured {
                key: "command-execution-shell-windows".to_string(),
            }
        );

        let posix = BuildShell::resolve_with_config(ShellHost::LINUX, &config, None);
        assert_eq!(posix.program(), OsStr::new("sh"));
        assert_eq!(posix.origin(), &BuildShellOrigin::PlatformDefault);
    }

    /// The OS-agnostic key applies everywhere, including Windows, replacing the
    /// platform default.
    #[test]
    fn generic_key_applies_on_every_platform() {
        let config = config(serde_json::json!({ "command-execution-shell": "bash -lc" }));

        for host in [ShellHost::LINUX, ShellHost::MACOS, ShellHost::WINDOWS] {
            let shell = BuildShell::resolve_with_config(host, &config, None);
            assert_eq!(shell.program(), OsStr::new("bash"), "{host:?}");
            assert_eq!(shell.args(), [OsString::from("-lc")], "{host:?}");
            assert_eq!(
                shell.origin(),
                &BuildShellOrigin::Configured {
                    key: "command-execution-shell".to_string(),
                },
                "{host:?}"
            );
        }
    }

    /// A per-OS key must not leak across operating systems that share an
    /// interpreter *family*. `-macos` and `-linux` are both POSIX hosts, so a
    /// resolver that keyed off the family (or off the compile target's
    /// `std::env::consts::OS`) would apply one on the other — and the mistake
    /// would be invisible on whichever OS CI happens to run.
    #[test]
    fn per_os_keys_do_not_leak_between_operating_systems_of_the_same_family() {
        let config = config(serde_json::json!({
            "command-execution-shell-macos": "bash -lc",
        }));

        let macos = BuildShell::resolve_with_config(ShellHost::MACOS, &config, None);
        assert_eq!(macos.program(), OsStr::new("bash"));
        assert_eq!(
            macos.origin(),
            &BuildShellOrigin::Configured {
                key: "command-execution-shell-macos".to_string(),
            }
        );

        let linux = BuildShell::resolve_with_config(ShellHost::LINUX, &config, None);
        assert_eq!(
            linux.program(),
            OsStr::new("sh"),
            "a -macos key must not apply on Linux"
        );
        assert_eq!(linux.origin(), &BuildShellOrigin::PlatformDefault);
    }

    /// Documented precedence: the OS-specific key beats the OS-agnostic one.
    #[test]
    fn per_os_key_beats_the_generic_key() {
        let config = config(serde_json::json!({
            "command-execution-shell": "sh -c",
            "command-execution-shell-windows": ["pwsh", "-NoProfile", "-Command"],
        }));

        let windows = BuildShell::resolve_with_config(ShellHost::WINDOWS, &config, None);
        assert_eq!(windows.program(), OsStr::new("pwsh"));
        assert_eq!(
            windows.args(),
            [OsString::from("-NoProfile"), OsString::from("-Command")],
            "an interpreter needing more than one leading argument must be expressible"
        );
    }

    /// The environment overlay is the same keys under their `AH_` spelling, and
    /// it obeys the same OS precedence.
    #[test]
    fn environment_overlay_maps_to_the_same_keys_and_precedence() {
        let config = config_from_environment([
            ("AH_COMMAND_EXECUTION_SHELL", "sh -c"),
            ("AH_COMMAND_EXECUTION_SHELL_WINDOWS", "pwsh -Command"),
            ("PATH", "/usr/bin"),
        ]);

        let windows = BuildShell::resolve_with_config(ShellHost::WINDOWS, &config, None);
        assert_eq!(windows.program(), OsStr::new("pwsh"));
        assert_eq!(windows.args(), [OsString::from("-Command")]);
        assert_eq!(
            windows.origin(),
            &BuildShellOrigin::Configured {
                key: "command-execution-shell-windows".to_string(),
            }
        );

        let posix = BuildShell::resolve_with_config(ShellHost::LINUX, &config, None);
        assert_eq!(posix.program(), OsStr::new("sh"));
    }

    /// Empty environment values are indistinguishable from unset ones: a
    /// scrubbed environment must not make Agent Harbor try to spawn `""`.
    #[test]
    fn empty_environment_values_are_treated_as_unset() {
        let config = config_from_environment([
            ("AH_COMMAND_EXECUTION_SHELL", ""),
            ("AH_COMMAND_EXECUTION_SHELL_WINDOWS", "   "),
        ]);
        assert!(config.is_empty());

        let shell = BuildShell::resolve_with_config(ShellHost::LINUX, &config, None);
        assert_eq!(shell.program(), OsStr::new("sh"));
        assert_eq!(shell.origin(), &BuildShellOrigin::PlatformDefault);
    }

    /// An unrecognised OS suffix in the *ambient environment* is ignored rather
    /// than fatal — see the rationale on `config_from_environment`. The loud
    /// rejection is asserted in `ah_config_types::command_execution`.
    #[test]
    fn unknown_environment_os_suffix_is_ignored_not_fatal() {
        let config = config_from_environment([("AH_COMMAND_EXECUTION_SHELL_WIN", "sh -c")]);
        assert!(config.is_empty());
    }

    /// The command is assembled as the interpreter's arguments followed by the
    /// whole script as one argument. Splitting the script would change its
    /// meaning.
    #[test]
    fn command_passes_the_script_as_one_argument() {
        let shell = BuildShell::resolve_with_config(ShellHost::LINUX, &empty_config(), None);
        let command = shell.command("echo one two && echo three");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            vec![OsStr::new("-c"), OsStr::new("echo one two && echo three")]
        );
        assert_eq!(command.get_program(), OsStr::new("sh"));
    }

    /// A multi-argument interpreter prefix keeps its arguments in order, ahead
    /// of the script.
    #[test]
    fn command_preserves_multi_argument_interpreter_prefixes() {
        let config = config(serde_json::json!({
            "command-execution-shell": ["pwsh", "-NoProfile", "-Command"],
        }));
        let shell = BuildShell::resolve_with_config(ShellHost::LINUX, &config, None);
        let command = shell.command("Write-Output hi");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            vec![
                OsStr::new("-NoProfile"),
                OsStr::new("-Command"),
                OsStr::new("Write-Output hi")
            ]
        );
    }

    /// Diagnostics name the interpreter that actually ran and, when it was the
    /// platform default, the configuration key that changes it.
    #[test]
    fn hint_names_the_interpreter_and_the_configuration_key() {
        let default = BuildShell::resolve_with_config(ShellHost::WINDOWS, &empty_config(), None);
        let hint = default.hint();
        assert!(
            hint.contains("cmd.exe /C"),
            "hint should name the shell: {hint}"
        );
        assert!(
            hint.contains(COMMAND_EXECUTION_SHELL_KEY),
            "hint should name the config key: {hint}"
        );
        assert!(
            hint.contains(COMMAND_EXECUTION_SHELL_OS_PREFIX),
            "hint should name the per-OS key form: {hint}"
        );

        let configured = BuildShell::resolve_with_config(
            ShellHost::WINDOWS,
            &config(serde_json::json!({ "command-execution-shell-windows": "bash -c" })),
            None,
        );
        let hint = configured.hint();
        assert!(
            hint.contains("bash -c"),
            "hint should name the shell: {hint}"
        );
        assert!(
            hint.contains("command-execution-shell-windows"),
            "a configured shell should name the key that selected it: {hint}"
        );
    }

    /// `cmd.exe` quoting applies to the Windows platform default and to an
    /// explicitly configured `cmd.exe` — the parsing rule is a property of the
    /// program, not of how it was chosen. Program paths use the selected
    /// program's slash convention, independent of the validating host. Similar
    /// names, POSIX shells, and PowerShell retain standard quoting. Asserted on
    /// every host.
    #[test]
    fn cmd_quoting_follows_the_program_not_the_selection_path() {
        assert_eq!(
            BuildShell::resolve_with_config(ShellHost::WINDOWS, &empty_config(), None).quoting(),
            ShellQuoting::CmdRaw
        );
        assert_eq!(
            BuildShell::resolve_with_config(ShellHost::LINUX, &empty_config(), None).quoting(),
            ShellQuoting::Standard
        );
        // An explicitly configured cmd.exe still parses like cmd.exe, so it must
        // still get raw quoting -- otherwise every command containing a quote is
        // corrupted.
        for spelling in [
            "cmd",
            "CMD",
            "cmd.exe",
            "CmD.ExE",
            r"C:\Windows\System32\CMD.EXE",
            "C:/Windows/System32/cmd.exe",
            r"C:\Program Files\Command Processor\cmd.exe",
            "/usr/bin/cmd.exe",
        ] {
            assert_eq!(
                BuildShell::resolve_with_config(
                    ShellHost::WINDOWS,
                    &config(serde_json::json!({ "command-execution-shell": [spelling, "/C"] })),
                    None,
                )
                .quoting(),
                ShellQuoting::CmdRaw,
                "{spelling} is cmd.exe and must use cmd.exe quoting"
            );
        }
        for spelling in [
            "bash",
            "pwsh",
            r"C:\Program Files\Git\bin\sh.exe",
            "notcmd.exe",
            "cmd.exe.bak",
            "cmd.com",
            r"C:\tools\notcmd.exe",
            "/opt/cmd.exe.bak",
            r"C:\tools\cmd.exe\bash.exe",
            r"C:\tools\cmd.exe\",
        ] {
            assert_eq!(
                BuildShell::resolve_with_config(
                    ShellHost::WINDOWS,
                    &config(serde_json::json!({ "command-execution-shell": [spelling, "-c"] })),
                    None,
                )
                .quoting(),
                ShellQuoting::Standard,
                "{spelling} follows CommandLineToArgvW rules"
            );
        }

        // Unix permits non-UTF-8 program paths. Invalid bytes outside an exact
        // cmd basename must neither panic nor turn a lookalike into cmd.exe.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;

            assert_eq!(
                quoting_for_program(OsStr::from_bytes(b"/tmp/\xff/cmd.exe")),
                ShellQuoting::CmdRaw
            );
            assert_eq!(
                quoting_for_program(OsStr::from_bytes(b"/tmp/cmd\xff.exe")),
                ShellQuoting::Standard
            );
        }
    }

    /// A command string containing double quotes — the ordinary way to write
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

        let shell = BuildShell::resolve_with_config(ShellHost::WINDOWS, &empty_config(), None);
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

    /// The OS identifier used to select a per-OS key is the same string
    /// `std::env::consts::OS` yields, so a `command-execution-shell-linux` key
    /// really does apply on Linux and a `-macos` key on macOS.
    #[test]
    fn host_os_identifier_matches_std_env_consts_os() {
        assert_eq!(ShellHost::current().os(), std::env::consts::OS);
        assert_eq!(ShellHost::current().platform(), ShellPlatform::host());
        assert!(
            ah_config_types::command_execution::is_known_os_suffix(ShellHost::current().os()),
            "this host's OS identifier ({}) must be a usable key suffix",
            ShellHost::current().os()
        );
    }
}
