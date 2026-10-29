// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hermetic, cross-platform stand-in for an agent CLI.
//!
//! Agent adapter tests need a "binary" that records how it was invoked and
//! replays a canned stdout, with no real agent installed. The obvious way to
//! write one is a `#!/bin/sh` script — and that is what these tests used to do —
//! but a shebang script is not an executable image on Windows: `CreateProcessW`
//! rejects it with `ERROR_BAD_EXE_FORMAT` (`os error 193`, "%1 is not a valid
//! Win32 application"), so every such test died at spawn time there.
//!
//! The Windows-native alternatives are worse, and this crate already documents
//! why in [`crate::binary_resolver`]: a `.bat`/`.cmd` launcher is not directly
//! launchable (`CreateProcessW` re-enters through `%COMSPEC% /c`), MSYS `sh`
//! cannot find it because it ignores `PATHEXT`, and Rust's fix for
//! CVE-2024-24576 rejects every argument containing CR or LF with
//! `InvalidInput("batch file arguments are invalid")`. Standing a fake agent up
//! as a batch file would therefore make the fixture the exact shape this crate
//! treats as unspawnable, and would put a `cmd.exe` quoting layer between the
//! adapter and the argv the test asserts on.
//!
//! So the fake is a real native executable instead: the
//! [`fake_agent_cli`](../../bin/fake_agent_cli.rs) binary, driven by a JSON
//! spec written next to it. [`install`] copies the binary under whatever name
//! the adapter expects (`agentapi`, `cursor-agent`, …, plus
//! [`std::env::consts::EXE_SUFFIX`]) and drops the spec beside it;
//! [`run_installed`] is what the binary itself executes. Configuration travels
//! on disk rather than through the environment because the *adapter under test*
//! owns the child's environment, so a fixture must not depend on inheriting
//! anything from the test process.
//!
//! Behaviour is defined to match the shell fakes it replaces byte for byte:
//!
//! | spec field | shell equivalent |
//! |---|---|
//! | [`FakeAgentCli::argv_log`] | `printf '%s\n' "$@" > LOG` |
//! | [`FakeAgentCli::cwd_log`] | `pwd > LOG` |
//! | [`FakeAppendLog`] | `{ echo "LABEL: …"; … } >> LOG` |
//! | [`FakeAgentCli::stdout`] | `cat <<'EOF'` … `EOF` |
//!
//! Every write uses `\n` line endings on all platforms, so the logs a test
//! parses are identical on Windows and Unix.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where a [`FakeAgentCli`] spec lives, given the installed fake's own path.
///
/// The spec sits next to the executable rather than in a fixed location so a
/// single fixture binary can be installed many times over, once per test, with
/// no shared mutable state between them. `agentapi` and `agentapi.exe` both map
/// to `agentapi.fake.json`, which is what lets [`install`] and [`run_installed`]
/// agree across platforms.
///
/// The installed name must not itself contain a `.`, or the derived spec path
/// would collide with a sibling fake; [`install`] rejects that up front.
fn spec_path(exe: &Path) -> PathBuf {
    exe.with_extension("fake.json")
}

/// One `LABEL: value` line appended to a [`FakeAppendLog`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum FakeLogValue {
    /// The whole argument vector joined with single spaces — what `"$@"`
    /// expands to inside a double-quoted shell word.
    Argv,
    /// An environment variable's value, or the empty string when it is unset,
    /// exactly like an unset `$VAR` expansion in a shell.
    Env(String),
}

impl FakeLogValue {
    /// Render this value from the fake's own process state.
    fn render(&self, args: &[String]) -> String {
        match self {
            Self::Argv => args.join(" "),
            Self::Env(name) => std::env::var(name).unwrap_or_default(),
        }
    }
}

/// An append-mode invocation log: one `label: value` line per entry, appended
/// as a block on every invocation.
///
/// Appending (rather than truncating) is what lets a test assert across several
/// calls to the same fake — the Antigravity contract tests drive
/// `new-conversation`, `send-message`, and `get-conversation-metadata` through
/// one installed fake and read the accumulated log at the end.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FakeAppendLog {
    /// The log file. Created on first use.
    pub path: PathBuf,
    /// The `(label, value)` pairs written, in order, on every invocation.
    pub lines: Vec<(String, FakeLogValue)>,
}

impl FakeAppendLog {
    /// Build an append log from string labels, for terser call sites.
    pub fn new(path: impl Into<PathBuf>, lines: Vec<(&str, FakeLogValue)>) -> Self {
        Self {
            path: path.into(),
            lines: lines.into_iter().map(|(label, value)| (label.to_string(), value)).collect(),
        }
    }
}

/// What an installed fake agent CLI does when it runs.
///
/// All fields are optional; the default spec is a binary that writes nothing
/// and exits successfully.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FakeAgentCli {
    /// Truncating log receiving one argument per line, each terminated by
    /// `\n` — the shell `printf '%s\n' "$@" > LOG`.
    ///
    /// Written as raw bytes with no shell in between, so an argument
    /// containing spaces, quotes, or non-ASCII text lands in the log exactly as
    /// the adapter passed it.
    pub argv_log: Option<PathBuf>,
    /// Truncating log receiving the fake's working directory plus a `\n` —
    /// the shell `pwd > LOG`.
    ///
    /// This is the OS-native path (`std::env::current_dir`), which is the point
    /// on Windows: MSYS `sh`'s `pwd` would report `/c/Users/…`, which no test
    /// can compare against the `C:\Users\…` path it configured.
    pub cwd_log: Option<PathBuf>,
    /// Appending invocation log — see [`FakeAppendLog`].
    pub append_log: Option<FakeAppendLog>,
    /// Replayed verbatim on stdout, followed by a single `\n`, matching the
    /// trailing newline a `cat <<'EOF'` heredoc emits.
    pub stdout: String,
}

/// Errors from installing or running a fake agent CLI.
#[derive(Debug, thiserror::Error)]
pub enum FakeAgentCliError {
    /// The fixture binary could not be copied, or a log/spec could not be
    /// written or read.
    #[error("fake agent CLI I/O failed at {path}: {source}")]
    Io {
        /// The path being operated on when the failure happened.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The spec could not be encoded or decoded.
    #[error("fake agent CLI spec at {path} is not valid JSON: {source}")]
    Spec {
        /// The spec file involved.
        path: PathBuf,
        /// The underlying serde error.
        #[source]
        source: serde_json::Error,
    },
    /// The requested install name would produce an ambiguous spec path.
    #[error("fake agent CLI name `{0}` must not contain `.`")]
    InvalidName(String),
    /// `std::env::current_exe` failed, so the running fake cannot find its
    /// spec.
    #[error("fake agent CLI could not locate its own executable: {0}")]
    CurrentExe(#[source] std::io::Error),
}

type Result<T> = std::result::Result<T, FakeAgentCliError>;

fn io_err(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> FakeAgentCliError {
    let path = path.into();
    move |source| FakeAgentCliError::Io { path, source }
}

/// Install `spec` as an executable named `name` inside `dir`, and return the
/// path to spawn.
///
/// `fixture_exe` is the `fake_agent_cli` binary, which an integration test gets
/// from `env!("CARGO_BIN_EXE_fake_agent_cli")`. It is copied rather than
/// symlinked so the fake carries the adapter-visible name (several adapters
/// branch on it — `AntigravityGuiAgent` only prefixes the `agentapi`
/// subcommand for a binary whose name starts with `agy`) and so the spec
/// resolves relative to a path unique to this install.
///
/// `std::fs::copy` carries the source's permission bits, so the copy is
/// executable on Unix without a separate `chmod`.
pub fn install(fixture_exe: &Path, dir: &Path, name: &str, spec: &FakeAgentCli) -> Result<PathBuf> {
    if name.contains('.') {
        return Err(FakeAgentCliError::InvalidName(name.to_string()));
    }

    let exe = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(fixture_exe, &exe).map_err(io_err(&exe))?;

    let spec_path = spec_path(&exe);
    let encoded = serde_json::to_vec_pretty(spec).map_err(|source| FakeAgentCliError::Spec {
        path: spec_path.clone(),
        source,
    })?;
    std::fs::write(&spec_path, encoded).map_err(io_err(&spec_path))?;

    Ok(exe)
}

/// Execute the spec installed next to the currently running executable.
///
/// This is the whole body of the `fake_agent_cli` binary. It is here, in the
/// library, so the writer ([`install`]) and the reader stay in one place and
/// cannot drift apart.
pub fn run_installed() -> Result<()> {
    let exe = std::env::current_exe().map_err(FakeAgentCliError::CurrentExe)?;
    let spec_path = spec_path(&exe);
    let encoded = std::fs::read(&spec_path).map_err(io_err(&spec_path))?;
    let spec: FakeAgentCli =
        serde_json::from_slice(&encoded).map_err(|source| FakeAgentCliError::Spec {
            path: spec_path,
            source,
        })?;

    run(&spec, &std::env::args().skip(1).collect::<Vec<_>>())
}

/// Run `spec` against an explicit argument vector (argv without argv[0]).
///
/// Split out from [`run_installed`] so the behaviour is unit-testable in-process
/// without spawning anything.
fn run(spec: &FakeAgentCli, args: &[String]) -> Result<()> {
    if let Some(path) = &spec.argv_log {
        let mut rendered = String::new();
        for arg in args {
            rendered.push_str(arg);
            rendered.push('\n');
        }
        std::fs::write(path, rendered).map_err(io_err(path))?;
    }

    if let Some(path) = &spec.cwd_log {
        let cwd = std::env::current_dir().map_err(io_err(path))?;
        std::fs::write(path, format!("{}\n", cwd.display())).map_err(io_err(path))?;
    }

    if let Some(log) = &spec.append_log {
        let mut rendered = String::new();
        for (label, value) in &log.lines {
            rendered.push_str(label);
            rendered.push_str(": ");
            rendered.push_str(&value.render(args));
            rendered.push('\n');
        }
        // Append, never truncate: successive invocations of one installed fake
        // accumulate into a single log the test reads at the end.
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log.path)
            .map_err(io_err(&log.path))?;
        file.write_all(rendered.as_bytes()).map_err(io_err(&log.path))?;
    }

    // Bytes, not `println!`: the replayed body must reach the adapter exactly as
    // the fixture defines it, and a locked `Stdout` on Windows must not perform
    // any newline translation.
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(spec.stdout.as_bytes()).map_err(io_err("<stdout>"))?;
    stdout.write_all(b"\n").map_err(io_err("<stdout>"))?;
    stdout.flush().map_err(io_err("<stdout>"))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// The logs must be byte-identical to what the `#!/bin/sh` fakes these
    /// replaced produced: one argument per line for `printf '%s\n' "$@"`,
    /// space-joined argv for `echo "ARGS: $@"`, and an unset variable
    /// rendering as the empty string (`echo "X: $UNSET"`).
    ///
    /// The *set* half of [`FakeLogValue::Env`] is covered end-to-end by the
    /// Antigravity contract tests, which assert on the handshake variables the
    /// adapter itself puts in the child's environment; reading them from a real
    /// child is the meaningful check, and it keeps this unit test free of
    /// process-global environment mutation.
    #[test]
    #[serial_test::parallel(env)]
    fn renders_shell_equivalent_logs() {
        let dir = tempdir().expect("tempdir");
        let argv_log = dir.path().join("argv.log");
        let append_log = dir.path().join("invocations.log");

        let spec = FakeAgentCli {
            argv_log: Some(argv_log.clone()),
            append_log: Some(FakeAppendLog::new(
                &append_log,
                vec![
                    ("ARGS", FakeLogValue::Argv),
                    (
                        "MISSING",
                        FakeLogValue::Env("AH_FAKE_AGENT_CLI_ABSENT".to_string()),
                    ),
                ],
            )),
            ..FakeAgentCli::default()
        };

        let args = ["--print".to_string(), "canary prompt".to_string()];
        run(&spec, &args).expect("first run");
        run(&spec, &args).expect("second run");

        assert_eq!(
            std::fs::read_to_string(&argv_log).expect("argv log"),
            "--print\ncanary prompt\n",
            "argv log must record one argument per line, spaces intact",
        );
        // Appending, so two invocations produce two blocks.
        assert_eq!(
            std::fs::read_to_string(&append_log).expect("append log"),
            "ARGS: --print canary prompt\nMISSING: \n".repeat(2),
            "the invocation log must append a block per call",
        );
    }

    /// A name carrying an extension would make two fakes in one directory share
    /// a spec file, so it is rejected rather than silently misbehaving.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_a_name_that_would_alias_the_spec_path() {
        let dir = tempdir().expect("tempdir");
        let fixture = dir.path().join("fixture");
        std::fs::write(&fixture, b"not really a binary").expect("write fixture");

        let error = install(&fixture, dir.path(), "agent.v2", &FakeAgentCli::default())
            .expect_err("a dotted name must be rejected");
        assert!(
            matches!(error, FakeAgentCliError::InvalidName(_)),
            "{error}"
        );
    }

    /// `install` must round-trip the spec to the path the installed executable
    /// will look it up from — the contract that keeps the writer and the reader
    /// in agreement across platforms.
    #[test]
    #[serial_test::parallel(env)]
    fn install_writes_the_spec_the_fake_reads_back() {
        let dir = tempdir().expect("tempdir");
        let fixture = dir.path().join("fixture");
        std::fs::write(&fixture, b"not really a binary").expect("write fixture");

        let spec = FakeAgentCli {
            stdout: "replayed body".to_string(),
            ..FakeAgentCli::default()
        };
        let installed = install(&fixture, dir.path(), "cursor-agent", &spec).expect("install");

        assert_eq!(
            installed.file_name().and_then(|n| n.to_str()),
            Some(format!("cursor-agent{}", std::env::consts::EXE_SUFFIX).as_str()),
            "the fake must carry the adapter-visible name",
        );
        let encoded = std::fs::read(spec_path(&installed)).expect("spec exists next to the fake");
        assert_eq!(
            serde_json::from_slice::<FakeAgentCli>(&encoded).expect("spec decodes"),
            spec,
        );
    }
}
