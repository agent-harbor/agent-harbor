// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a workspace inspection runs `git`.
//!
//! A local server runs plain `git` in its own workspace ([`GitInvocation::plain`],
//! unchanged behaviour). A hosted executor runs the same inspection code in a
//! TENANT-CONTROLLED repository, whose configuration can name commands for git
//! to run (`core.fsmonitor`, `filter.<driver>.clean`/`process`,
//! `diff.<driver>.textconv`/`command`, `diff.external`, hooks), so it builds a
//! hardened invocation instead ([`GitInvocation::hardened_for`];
//! `specs/Executor-Enrollment.md` §6.9 "Git"). This type only carries the
//! program, the leading arguments and the environment; the code that runs the
//! inspection is shared.
//!
//! # What "hardened" means
//!
//! The same on every platform; only the null device differs (`/dev/null`,
//! `NUL`):
//!
//! - no system or global configuration (`GIT_CONFIG_NOSYSTEM=1`,
//!   `GIT_CONFIG_GLOBAL=<null device>`), and none of the inherited variables
//!   that redirect git (`GIT_DIR`, `GIT_INDEX_FILE`, `GIT_CONFIG_PARAMETERS`,
//!   `GIT_EXTERNAL_DIFF`, …);
//! - command-line overrides, which outrank every configuration file, for the
//!   repository settings that run a program: `core.fsmonitor=false`,
//!   `core.hooksPath=<null device>`, an empty `core.sshCommand` /
//!   `core.askPass` / `credential.helper`, `protocol.allow=never`, and, for
//!   every filter or diff driver the repository's configuration names, an empty
//!   `clean`, `smudge`, `process`, `textconv` and `command` (git runs none of
//!   them when empty — `convert.c` `apply_filter`);
//! - `--no-ext-diff --no-textconv` on every `diff`;
//! - no opportunistic index writes (`GIT_OPTIONAL_LOCKS=0`), and an inspection
//!   that must stage (the task diff's `git add -N`) stages into a private copy
//!   of the index ([`GitInvocation::private_index`]), never the repository's.
//!
//! git's own ownership check (`safe.directory`) is left in force: a repository
//! the invoking identity does not own is refused, never waved through.

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The platform's null device, for a configuration file that must be empty.
#[cfg(windows)]
pub const NULL_DEVICE: &str = "NUL";
/// The platform's null device, for a configuration file that must be empty.
#[cfg(not(windows))]
pub const NULL_DEVICE: &str = "/dev/null";

/// The oldest git a hardened inspection runs with, `(major, minor)`:
/// `rev-parse --path-format=absolute` (git 2.31), which the executor uses to
/// check where a repository's git directories are, and `worktree list -z`
/// (git 2.36), which resolves a sub-session's linked worktree
/// (`specs/Executor-Enrollment.md` §6.9 "Git").
pub const MIN_HARDENED_GIT_VERSION: (u32, u32) = (2, 36);

/// How long git may take to answer a question about a repository. It waits for a
/// writer where the repository has a pipe in place of a file.
pub const QUESTION_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// `(major, minor)` of a `git --version` line (`git version 2.43.0`,
/// `git version 2.55.0.windows.5`); `None` when it is not one.
pub fn parse_git_version(text: &str) -> Option<(u32, u32)> {
    let version = text.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|ch: char| !ch.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// Inherited variables a hardened invocation removes: each redirects git to a
/// repository, an index, a configuration or a program the caller did not
/// choose (<https://git-scm.com/docs/git#_environment_variables>).
const REDIRECTING_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_SYSTEM",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
    "GIT_ATTR_SOURCE",
];

/// The program, leading arguments and environment of every `git` an
/// inspection runs.
#[derive(Debug, Clone)]
pub struct GitInvocation {
    /// The `git` program.
    pub program: PathBuf,
    /// Arguments placed before the subcommand (`-c key=value` overrides).
    pub leading_args: Vec<OsString>,
    /// Variables set for every invocation.
    pub env: Vec<(OsString, OsString)>,
    /// Variables removed from the inherited environment.
    pub env_remove: Vec<OsString>,
    /// Whether the invocation is hardened against the repository's own
    /// configuration. A hardened diff also passes `--no-ext-diff` and
    /// `--no-textconv`, so neither an external diff driver nor a textconv
    /// command runs whatever the configuration says.
    pub hardened: bool,
}

impl GitInvocation {
    /// Plain `git` from `PATH`, with the inherited environment: what a local
    /// server has always run.
    pub fn plain() -> Self {
        Self {
            program: PathBuf::from("git"),
            leading_args: Vec::new(),
            env: Vec::new(),
            env_remove: Vec::new(),
            hardened: false,
        }
    }

    /// The hardened base: environment and fixed overrides, before the
    /// repository's own drivers are known.
    fn hardened_base() -> Self {
        let mut invocation = Self {
            hardened: true,
            ..Self::plain()
        };
        invocation.env_remove = REDIRECTING_VARIABLES.iter().map(OsString::from).collect();
        invocation.env = [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", NULL_DEVICE),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_PAGER", "cat"),
        ]
        .into_iter()
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect();
        for setting in [
            "core.fsmonitor=false".to_string(),
            format!("core.hooksPath={NULL_DEVICE}"),
            "core.sshCommand=".to_string(),
            "core.askPass=".to_string(),
            "core.pager=cat".to_string(),
            "core.editor=".to_string(),
            "credential.helper=".to_string(),
            "protocol.allow=never".to_string(),
            "diff.external=".to_string(),
            "diff.ignoreSubmodules=all".to_string(),
            "submodule.recurse=false".to_string(),
        ] {
            invocation.push_override(&setting);
        }
        invocation
    }

    fn push_override(&mut self, setting: &str) {
        self.leading_args.push(OsString::from("-c"));
        self.leading_args.push(OsString::from(setting));
    }

    /// A hardened invocation for inspections of the repository at `repo`:
    /// [`Self::hardened_base`] plus an empty command for every filter and diff
    /// driver the repository's configuration (with its includes) defines.
    ///
    /// The drivers are enumerated with the hardened base itself, so only the
    /// repository's own configuration is read. A directory that is not a
    /// repository has no drivers.
    pub fn hardened_for(repo: &Path) -> Self {
        let mut invocation = Self::hardened_base();
        let names = invocation
            .std_command(
                repo,
                &[
                    "config",
                    "--includes",
                    "--name-only",
                    "-z",
                    "--get-regexp",
                    r"^(filter|diff)\.",
                ],
            )
            .reliable_output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout)
            .unwrap_or_default();
        let mut drivers: Vec<(String, String)> = Vec::new();
        for name in names.split(|byte| *byte == 0).filter(|name| !name.is_empty()) {
            let name = String::from_utf8_lossy(name);
            if let Some(driver) = driver_of(&name) {
                if !drivers.contains(&driver) {
                    drivers.push(driver);
                }
            }
        }
        for (section, driver) in drivers {
            let variables: &[&str] = if section == "filter" {
                &["clean", "smudge", "process"]
            } else {
                &["textconv", "command"]
            };
            for variable in variables {
                invocation.push_override(&format!("{section}.{driver}.{variable}="));
            }
            if section == "filter" {
                invocation.push_override(&format!("{section}.{driver}.required=false"));
            }
        }
        invocation
    }

    /// The version of the `git` this invocation runs, `(major, minor)`;
    /// `None` when it cannot be run or does not answer `git --version`.
    pub fn version(&self) -> Option<(u32, u32)> {
        let command = self.version_command();
        // Bounded: a `git` wrapper that never answers must not hang the
        // caller; it is killed (with its process group) and treated as an
        // unknown version.
        let output = match ah_proc_contain::bounded_output::probe_output(
            command,
            ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT,
        ) {
            Ok(output) => output,
            Err(error) => {
                if !error.is_not_found() {
                    tracing::warn!(error = %error, "git version probe failed");
                }
                return None;
            }
        };
        if !output.status.success() {
            return None;
        }
        parse_git_version(&String::from_utf8_lossy(&output.stdout))
    }

    /// This invocation with `name` set to `value` as well.
    #[must_use]
    pub fn with_env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        let name = name.into();
        self.env.retain(|(existing, _)| *existing != name);
        self.env.push((name, value.into()));
        self
    }

    /// For a hardened invocation, a copy of this invocation that stages into a
    /// private copy of the repository's index (`GIT_INDEX_FILE`), with the
    /// directory that holds it; dropping the directory removes the copy. A
    /// plain invocation is returned unchanged, with no directory: a local
    /// server's inspection has always used the repository's index.
    pub fn private_index(&self, repo: &Path) -> std::io::Result<(Self, Option<tempfile::TempDir>)> {
        if !self.hardened {
            return Ok((self.clone(), None));
        }
        let holder = tempfile::Builder::new().prefix("ah-git-index-").tempdir()?;
        let private = holder.path().join("index");
        let output = self
            .std_command(repo, &["rev-parse", "--git-path", "index"])
            .reliable_output()?;
        if output.status.success() {
            let index = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let index = repo.join(index);
            // The repository's index is read, never written. A missing index
            // (a repository with nothing staged yet) starts the copy empty.
            match std::fs::read(&index) {
                Ok(bytes) => std::fs::write(&private, bytes)?,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        Ok((
            self.clone().with_env("GIT_INDEX_FILE", private.as_os_str()),
            Some(holder),
        ))
    }

    fn apply<C>(
        &self,
        command: &mut C,
        set: impl Fn(&mut C, &OsString, &OsString),
        remove: impl Fn(&mut C, &OsString),
    ) {
        for name in &self.env_remove {
            remove(command, name);
        }
        for (name, value) in &self.env {
            set(command, name, value);
        }
    }

    /// `git --version`, with this invocation's environment.
    fn version_command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(&self.program);
        ah_core::server_secrets::scrub_std(&mut command);
        command.arg("--version");
        self.apply(
            &mut command,
            |command, name, value| {
                command.env(name, value);
            },
            |command, name| {
                command.env_remove(name);
            },
        );
        command
    }

    /// An async command for `git <leading args> <args>` in `cwd`.
    pub fn tokio_command(&self, cwd: &Path, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.program);
        // A repository's hooks and configured helpers run under Git.
        ah_core::server_secrets::scrub_tokio(&mut command);
        command.args(&self.leading_args).args(args).current_dir(cwd);
        self.apply(
            &mut command,
            |command, name, value| {
                command.env(name, value);
            },
            |command, name| {
                command.env_remove(name);
            },
        );
        command
    }

    /// A blocking command for `git <leading args> <args>` in `cwd`.
    pub fn std_command(&self, cwd: &Path, args: &[&str]) -> std::process::Command {
        let mut command = std::process::Command::new(&self.program);
        // A repository's hooks and configured helpers run under Git.
        ah_core::server_secrets::scrub_std(&mut command);
        command.args(&self.leading_args).args(args).current_dir(cwd);
        self.apply(
            &mut command,
            |command, name, value| {
                command.env(name, value);
            },
            |command, name| {
                command.env_remove(name);
            },
        );
        command
    }

    /// `args` followed by the flags a hardened diff adds (`--no-ext-diff`,
    /// `--no-textconv`); unchanged for a plain invocation.
    pub fn diff_args<'a>(&self, args: &[&'a str]) -> Vec<&'a str> {
        let mut out = Vec::with_capacity(args.len() + 2);
        let mut iter = args.iter();
        // `diff` is first: the flags follow it, before any revision or path.
        if let Some(first) = iter.next() {
            out.push(*first);
            if self.hardened && *first == "diff" {
                out.push("--no-ext-diff");
                out.push("--no-textconv");
            }
        }
        out.extend(iter);
        out
    }
}

impl Default for GitInvocation {
    fn default() -> Self {
        Self::plain()
    }
}

/// `(section, driver)` of a configuration name such as `filter.lfs.clean` or
/// `diff.my.driver.textconv` (the subsection is everything between the first
/// and the last dot); `None` for a name without a subsection.
fn driver_of(name: &str) -> Option<(String, String)> {
    let (section, rest) = name.split_once('.')?;
    let (driver, _variable) = rest.rsplit_once('.')?;
    if driver.is_empty() || driver.contains(['=', '\n', '\0']) {
        return None;
    }
    Some((section.to_ascii_lowercase(), driver.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each of the three ways this builds a Git command, one by one.
    #[test]
    #[serial_test::parallel(env)]
    fn git_commands_inherit_no_server_secret() {
        use ah_core::server_secrets::command_is_scrubbed;
        let git = GitInvocation::plain();
        let cwd = std::path::Path::new(".");
        assert!(command_is_scrubbed(&git.version_command()), "version");
        assert!(
            command_is_scrubbed(&git.std_command(cwd, &["status"])),
            "std"
        );
        assert!(
            command_is_scrubbed(git.tokio_command(cwd, &["status"]).as_std()),
            "tokio"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_plain_invocation_adds_nothing_and_a_hardened_diff_disables_drivers() {
        let plain = GitInvocation::plain();
        assert_eq!(plain.diff_args(&["diff", "HEAD"]), vec!["diff", "HEAD"]);
        let hardened = GitInvocation {
            hardened: true,
            ..GitInvocation::plain()
        };
        assert_eq!(
            hardened.diff_args(&["diff", "--stat", "HEAD"]),
            vec!["diff", "--no-ext-diff", "--no-textconv", "--stat", "HEAD"]
        );
        assert_eq!(
            hardened.diff_args(&["ls-files", "--others"]),
            vec!["ls-files", "--others"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn git_versions_are_read_from_every_platforms_spelling() {
        assert_eq!(parse_git_version("git version 2.43.0\n"), Some((2, 43)));
        assert_eq!(
            parse_git_version("git version 2.55.0.windows.5"),
            Some((2, 55))
        );
        assert_eq!(
            parse_git_version("git version 2.39.5 (Apple Git-154)"),
            Some((2, 39))
        );
        assert_eq!(parse_git_version("git version 2"), None);
        assert_eq!(parse_git_version("hg version 2.43"), None);
        assert!((2, 30) < MIN_HARDENED_GIT_VERSION && (2, 36) >= MIN_HARDENED_GIT_VERSION);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn driver_names_keep_their_subsection() {
        assert_eq!(
            driver_of("filter.lfs.clean"),
            Some(("filter".to_string(), "lfs".to_string()))
        );
        assert_eq!(
            driver_of("diff.my.driver.textconv"),
            Some(("diff".to_string(), "my.driver".to_string()))
        );
        assert_eq!(driver_of("diff.external"), None);
    }
}
