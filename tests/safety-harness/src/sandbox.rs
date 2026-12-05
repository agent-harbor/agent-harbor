// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 2: the workload runs in the Agent Harbor sandbox with the host's
//! root and home read-only.
//!
//! The launcher is a trait so the fail-closed tests can substitute a broken
//! one (no sandbox at all, a sandbox without `--static-mode`) and watch the
//! preflight refuse it. The harness never trusts a launcher's description of
//! itself: [`crate::SafetyHarness::establish`] probes what the launched
//! workload can actually write.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a launch needs to know about the sandbox it builds.
#[derive(Debug, Clone)]
pub struct LaunchRequest<'a> {
    /// The one read-write area (the harness's `rw/` directory).
    pub rw_dir: &'a Path,
    /// Working directory of the workload; inside `rw_dir`.
    pub cwd: &'a Path,
    /// `(source, target)` read-only binds (recording stubs over absolute
    /// command paths).
    pub readonly_binds: &'a [(PathBuf, PathBuf)],
    /// The workload's argv.
    pub argv: &'a [OsString],
}

/// Builds the host-side command that runs a workload in a sandbox.
pub trait SandboxLauncher: Send + Sync + std::fmt::Debug {
    /// The command; the harness sets its stdio.
    fn command(&self, request: &LaunchRequest<'_>) -> Command;

    /// What this launcher's sandbox *is*, for the establishment log.
    ///
    /// The default is the launcher's `Debug` form, which is all there is to
    /// say about a launcher whose configuration is its argv. A launcher whose
    /// sandbox is described by a document — the macOS Seatbelt profile — hands
    /// that document over instead, so a reader of a harness log sees the
    /// rules that were in force rather than having to reconstruct them.
    ///
    /// It describes **this** launcher, so a fail-closed test that substitutes
    /// a weakened one gets the weakened description in the log: the evidence
    /// can never name a sandbox that was not the one used.
    fn describe(&self, request: &LaunchRequest<'_>) -> String {
        let _ = request;
        format!("{self:?}")
    }
}

/// The production launcher: `sbx-helper --static-mode --rw-dir <rw>` with
/// the stubs bound read-only (`--ro-bind`). Static mode seals the whole mount
/// tree read-only, re-opens only the read-write directory, a private `/tmp`,
/// `/dev/shm` and `/proc`, and always gives the workload a private network
/// namespace (`crates/sbx-helper`, `specs/Sandboxing/Local-Sandboxing-on-Linux.md`
/// §5.4.1).
#[derive(Debug, Clone)]
pub struct SbxHelperLauncher {
    helper: PathBuf,
}

impl SbxHelperLauncher {
    /// Use the `sbx-helper` binary at `helper`.
    pub fn new(helper: impl Into<PathBuf>) -> Self {
        Self {
            helper: helper.into(),
        }
    }

    /// The helper binary.
    pub fn helper(&self) -> &Path {
        &self.helper
    }
}

impl SandboxLauncher for SbxHelperLauncher {
    fn command(&self, request: &LaunchRequest<'_>) -> Command {
        let mut command = Command::new(&self.helper);
        command
            .arg("--static-mode")
            .arg("--rw-dir")
            .arg(request.rw_dir)
            .arg("-C")
            .arg(request.cwd);
        for (source, target) in request.readonly_binds {
            command.arg("--ro-bind").arg(source).arg(target);
        }
        command.arg("--").args(request.argv);
        command
    }
}

/// Bound on [`resolve_sbx_helper`]'s fallback `cargo build`. Deliberately
/// generous: on a cold checkout that build compiles `sbx-helper`'s ~120
/// dependencies (`sandbox-core`, `sandbox-fs`, `clap`, `tokio`), which takes
/// minutes, and it may also queue behind another Cargo process on the
/// package-cache lock. It is a backstop against a wedged or deadlocked build,
/// not a performance budget: when it fires the harness reports a layer error
/// instead of waiting forever. Under `cargo nextest` nothing waits here at
/// all — the `build-sbx-helper` setup script has already built the helper.
///
/// Killing the bound only kills `cargo`; its `rustc` children are not in a
/// namespace of their own and may run on briefly. That is acceptable for a
/// build this stuck, and the error says what to do instead.
const FALLBACK_BUILD_LIMIT: Duration = Duration::from_secs(900);

/// Locate `sbx-helper`: `AH_SBX_HELPER_BIN` when set, otherwise build it from
/// this checkout (`cargo build -p sbx-helper`; a no-op when fresh) and use
/// `<target>/debug/sbx-helper`. Building rather than trusting an existing
/// binary keeps a stale helper (one predating `--ro-bind`) from being used.
///
/// Under `cargo nextest` the build normally happens once, in the setup phase:
/// the `build-sbx-helper` setup script in `.config/nextest.toml` runs
/// `scripts/build-sbx-helper-for-tests.sh`, which builds the helper and passes
/// its path to every test in `AH_SBX_HELPER_BIN`. That keeps the build out of
/// each test's time budget and off Cargo's package-cache lock — building it
/// here instead made all 21 sandbox tests time out on a cold tree. The build
/// below is the fallback for a runner without that setup script (a plain
/// `cargo test -p ah-safety-harness`), and it is bounded: a wedged build
/// fails closed with a layer error rather than waiting forever.
pub fn resolve_sbx_helper() -> Result<PathBuf, String> {
    resolve_workspace_binary("AH_SBX_HELPER_BIN", "sbx-helper")
}

/// [`resolve_sbx_helper`]'s mechanism, for any binary of this workspace that
/// a layer needs: `env_var` when it names a file, otherwise
/// `cargo build -p <name> --bin <name>` in this checkout and
/// `<target>/debug/<name>`.
///
/// The package and the binary share a name for both of this harness's
/// helpers (`sbx-helper`, `ah-macos-launcher`), so one argument names both.
///
/// # Errors
///
/// `env_var` naming something that is not a file; no workspace root above
/// this crate; a scratch directory that cannot be made; a build that fails
/// or overruns [`FALLBACK_BUILD_LIMIT`]; a build that succeeds without
/// leaving the binary behind.
pub(crate) fn resolve_workspace_binary(env_var: &str, name: &str) -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os(env_var) {
        let path = PathBuf::from(path);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(format!("{env_var}={} is not a file", path.display()))
        };
    }
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|p| p.join("Justfile").is_file())
        .map(Path::to_path_buf)
        .ok_or("cannot find the workspace root above the safety-harness crate")?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let scratch = tempfile::Builder::new()
        .prefix("ah-sandbox-helper-build-")
        .tempdir()
        .map_err(|e| format!("create a scratch directory for the {name} build: {e}"))?;
    let mut command = Command::new(&cargo);
    command.args(["build", "-p", name, "--bin", name]).current_dir(&workspace);
    let output = run_bounded(command, scratch.path(), FALLBACK_BUILD_LIMIT)
        .map_err(|e| format!("run cargo build -p {name}: {e}"))?;
    if output.timed_out {
        return Err(format!(
            "cargo build -p {name} did not finish within {}s and was killed, so the sandbox \
             cannot be provided. Under `cargo nextest` the helper is built once in the setup \
             phase (.config/nextest.toml), which exports {env_var}; set that variable to a \
             freshly built `{name}` to skip this build. Build output:\n{}",
            FALLBACK_BUILD_LIMIT.as_secs(),
            output.describe()
        ));
    }
    if !output.status.is_some_and(|status| status.success()) {
        return Err(format!(
            "cargo build -p {name} failed ({:?}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|p| {
            if p.is_absolute() {
                p
            } else {
                workspace.join(p)
            }
        })
        .unwrap_or_else(|| workspace.join("target"));
    let binary = target.join("debug").join(name);
    if binary.is_file() {
        Ok(binary)
    } else {
        Err(format!(
            "cargo build succeeded but {} is missing",
            binary.display()
        ))
    }
}

/// Output of a bounded run.
#[derive(Debug)]
pub struct RunOutput {
    /// The exit status, or `None` when the run was killed at its bound.
    pub status: Option<std::process::ExitStatus>,
    /// Everything the run wrote to its standard output.
    pub stdout: Vec<u8>,
    /// Everything the run wrote to its standard error.
    pub stderr: Vec<u8>,
    /// Whether the run was killed at its wall-clock bound.
    pub timed_out: bool,
}

impl RunOutput {
    /// Whether the run exited successfully. A run that was killed at its
    /// bound, or whose status could not be collected, did not.
    #[must_use]
    pub fn success(&self) -> bool {
        !self.timed_out && self.status.is_some_and(|status| status.success())
    }

    /// The status and both streams, for a failure message.
    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "status: {:?}{}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
            self.status,
            if self.timed_out {
                " (timed out, killed)"
            } else {
                ""
            },
            String::from_utf8_lossy(&self.stdout),
            String::from_utf8_lossy(&self.stderr)
        )
    }
}

/// Run `command` with null stdin and captured output, killing it after
/// `limit`. Output goes through files rather than pipes so a chatty child
/// cannot block on a full pipe while we poll.
pub(crate) fn run_bounded(
    command: Command,
    scratch: &Path,
    limit: Duration,
) -> std::io::Result<RunOutput> {
    run_bounded_adopting(command, scratch, limit, &|_| Ok(()))
}

/// [`run_bounded`], with `adopt` called on the child's pid immediately after
/// the spawn and before the first poll.
///
/// That is layer 7: a launch has to be inside the case's boundary *before*
/// it can fork, or a descendant it starts in the meantime is outside the
/// boundary and survives the case. An `adopt` that fails is a layer-7
/// failure, so the child is killed and the error returned — the launch never
/// continues uncontained.
pub(crate) fn run_bounded_adopting(
    mut command: Command,
    scratch: &Path,
    limit: Duration,
    adopt: &dyn Fn(u32) -> Result<(), String>,
) -> std::io::Result<RunOutput> {
    let stdout_path = scratch.join(format!("stdout-{}", uuid::Uuid::new_v4().simple()));
    let stderr_path = scratch.join(format!("stderr-{}", uuid::Uuid::new_v4().simple()));
    let stdout = std::fs::File::create(&stdout_path)?;
    let stderr = std::fs::File::create(&stderr_path)?;
    let mut child = command.stdin(Stdio::null()).stdout(stdout).stderr(stderr).spawn()?;
    if let Err(reason) = adopt(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&stdout_path);
        let _ = std::fs::remove_file(&stderr_path);
        return Err(std::io::Error::other(reason));
    }
    let deadline = Instant::now() + limit;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            timed_out = true;
            // The sandbox's PID 1 is the helper's grandchild, behind the
            // setup helper; both carry a parent-death signal (sbx-helper's
            // launcher lifecycle), so killing the helper tears the PID
            // namespace down with it.
            let _ = child.kill();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let read = |p: &Path| std::fs::read(p).unwrap_or_default();
    let output = RunOutput {
        status,
        stdout: read(&stdout_path),
        stderr: read(&stderr_path),
        timed_out,
    };
    // Both files were created by this function inside the harness's own
    // scratch directory.
    let _ = std::fs::remove_file(&stdout_path);
    let _ = std::fs::remove_file(&stderr_path);
    Ok(output)
}
