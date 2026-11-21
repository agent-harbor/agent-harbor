// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "windows")]
// This file writes two kinds of developer-facing message:
//   1. `[skip]` lines when a Windows-side prerequisite (WinFsp mount,
//      Detours harness) is not present — the test returns early so the
//      developer sees why it was a no-op.
//   2. diagnostic dumps (`=== fork-probe ===`, captured child output) so
//      a CI log carries the context next to the assertion.
// Both go through the `skip` / `diag` helpers below, which write with
// `writeln!(std::io::stdout(), …)`.  `clippy.toml` disallows
// `std::io::_print` / `std::io::_eprint` repo-wide (see
// `specs/Logging-Guidelines.md`), so `println!` / `eprintln!` are
// out — and routing every message through two helpers is better than a
// file-scope `allow` regardless, because it keeps the format in one
// place.  Same pattern as `crates/agentharborfs-daemon/tests/windows_fd_open.rs`.

//! Windows file-isolation integration tests for `ah sandbox` with
//! the AgentHarborFS provider.
//!
//! Why this file exists
//! --------------------
//!
//! Prior to 2026-05, the entire Windows-sandbox e2e suite at
//! `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` exercised Detours-based
//! DLL injection using a test-only helper `inject::launch_with_dll()`.
//! That helper bypassed the real `ah sandbox` CLI path. Meanwhile
//! the production `ah-cli/src/sandbox.rs` Windows branch was calling
//! `ah_sandbox_windows::run_in_job_object()` — a function explicitly
//! documented to NOT inject any DLL ("DLL injection is intentionally
//! NOT used here..."). As a result, every `ah sandbox --fs-snapshots
//! agentharborfs-interpose` invocation spawned an un-hooked bash that wrote
//! straight to host NTFS, and the test suite passed because no test
//! exercised the actual CLI path with a real file-isolation assertion.
//!
//! The fix wires DLL injection through a new
//! `run_in_job_object_with_dlls` entry point and the CLI now passes
//! the AgentHarborFS interpose shim into it. These tests pin that behavior
//! by:
//!   1. Invoking the real `ah sandbox` binary as a subprocess.
//!   2. Writing a uniquely-named file FROM INSIDE the sandbox.
//!   3. Asserting the file does NOT exist on the host workspace afterwards.
//!
//! If isolation breaks again (the DLL fails to inject, the shim
//! mis-routes the path, the Job-Object spawn regresses to plain
//! CreateProcessW, etc.) the assertion at step 3 fires immediately and
//! identifies the test as a real-world CLI-level regression — not a
//! mere unit-test failure on a code path users don't exercise.
//!
//! Prerequisites
//! -------------
//!
//! The tests need an AgentHarborFS WinFsp mount: the one whose control file
//! the `AGENTHARBORFS_CONTROL_PATH` env var names, else a private host this
//! test process starts on a mount point of its own and that stops when the
//! process exits (`process_host`). The per-user default mount point
//! (`ah-domain-types::get_default_mount_point()`) is never used. When no
//! mount can be had (WinFsp missing) the tests skip with a clear message
//! rather than fail.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Deadline-bounded child waits, shared with the cross-platform path-class suite.
#[path = "common/bounded_command.rs"]
mod bounded_command;

/// Every bash probe is handed to MSYS2 bash as a file: a `bash -c` script
/// longer than the MSYS2 runtime's command-line glob buffer arrives cut short.
#[path = "common/bash_script.rs"]
mod bash_script;
use bash_script::BashScript;

/// Path to the `ah.exe` integration tests should drive. Cargo populates
/// `CARGO_BIN_EXE_ah` automatically for integration tests in the
/// ah-cli crate (the test sees the same binary nextest just built),
/// which is the canonical pattern used by every other ah-cli
/// integration test. We never run `cargo build` from inside a test —
/// the binaries are built ahead-of-time by
/// `just build-rust-test-binaries` (see `CARGO_BUILD_RUST_TEST_BINARIES_WINDOWS`
/// in the Justfile).
fn ah_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// A `Command` running the `ah` at `ah` with an Agent Harbor state root that
/// is not the developer's: the `AH_HOME` the test runner exported
/// (`scripts/run-test-suite.sh`), else a directory under Cargo's temporary
/// directory for integration tests. Before it starts its workload, `ah
/// sandbox` writes the built-in Extensions into
/// `$AH_HOME/cache/builtin-extensions`, and without `AH_HOME` that is the
/// developer's own configuration directory.
fn ah_command(ah: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(ah);
    if std::env::var_os("AH_HOME").is_none_or(|home| home.is_empty()) {
        let ah_home = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("sandbox-workspace-agentharborfs-windows-ah-home");
        std::fs::create_dir_all(&ah_home).expect("create the sandboxes' AH_HOME");
        command.env("AH_HOME", ah_home);
    }
    command
}

/// Resolve an AgentHarborFS WinFsp control endpoint: the one
/// `AGENTHARBORFS_CONTROL_PATH` names (e.g. CI's
/// `start-agentharborfs-winfsp-host-ci.ps1` step), else this test process's
/// own host ([`process_host`]), which stays up for as long as the returned
/// value is held.
///
/// Returns `None` only when host-binary location or the WinFsp mount itself
/// fail — in that case the test prints a clear diagnostic and skips.
fn resolve_agentharborfs_control_path() -> Option<ControlPath> {
    if let Ok(p) = std::env::var("AGENTHARBORFS_CONTROL_PATH") {
        let candidate = PathBuf::from(p);
        if candidate.exists() {
            return Some(ControlPath {
                path: candidate,
                _host: None,
            });
        }
    }
    let host = process_host()?;
    Some(ControlPath {
        path: host.control_path.clone(),
        _host: Some(host),
    })
}

/// The control path [`resolve_agentharborfs_control_path`] found, holding a
/// lease on this process's host ([`process_host`]) when it is that host's.
struct ControlPath {
    path: PathBuf,
    _host: Option<std::sync::Arc<ProcessHost>>,
}

impl std::ops::Deref for ControlPath {
    type Target = std::path::Path;

    fn deref(&self) -> &std::path::Path {
        &self.path
    }
}

impl AsRef<std::ffi::OsStr> for ControlPath {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.path.as_os_str()
    }
}

impl AsRef<std::path::Path> for ControlPath {
    fn as_ref(&self) -> &std::path::Path {
        &self.path
    }
}

/// The AgentHarborFS host this test process owns: a private host on a mount
/// point inside a temporary directory of its own, with its session backstore
/// beside it, shared by every test of the process that is running at the
/// time. Started on first use; when the last test holding it (through a
/// [`ControlPath`]) ends, passed or failed, the host is stopped and the
/// directory removed, and a later test starts another.
///
/// It used to be a detached host at the per-user default mount point
/// (`%LOCALAPPDATA%\AgentHarbor\agentharborfs`), which nothing ever
/// stopped: a plain `cargo test` mounted the developer's own profile, and the
/// host outlived the run. Then it was one host per process, kept in a
/// `static` that is never dropped: the operating system stopped the host at
/// the process's exit, but its `ah-afs-test-host-*` directory was left in the
/// temporary directory by every test process. The host still runs in the
/// kill-on-close job object of the [`WinFspHost`] this process holds, so a
/// test process killed outright takes its host with it (only the directory
/// is then left behind). Every `ah sandbox` a test starts is handed its
/// control path (`AGENTHARBORFS_CONTROL_PATH`), and a child given one neither
/// spawns nor joins a host of its own.
fn process_host() -> Option<std::sync::Arc<ProcessHost>> {
    static HOST: std::sync::Mutex<std::sync::Weak<ProcessHost>> =
        std::sync::Mutex::new(std::sync::Weak::new());
    let mut current = HOST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(host) = current.upgrade() {
        return Some(host);
    }
    let root = match tempfile::Builder::new().prefix("ah-afs-test-host-").tempdir() {
        Ok(root) => root,
        Err(e) => {
            tracing::warn!("[skip] no directory for the test's AgentHarborFS host: {e}");
            return None;
        }
    };
    // The overlay's lower root the per-user host derived from this
    // process's working directory: the repository.
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .ok()?;
    let backstore = root.path().join("backstore");
    let args = [
        std::ffi::OsString::from("--workspace-root"),
        workspace.into_os_string(),
        std::ffi::OsString::from("--backstore-root"),
        backstore.into_os_string(),
    ];
    match ah_fs_snapshots::winfsp_host::WinFspHost::start_with_args(
        &root.path().join("mount"),
        ah_fs_snapshots::winfsp_host::DEFAULT_READY_TIMEOUT,
        &args,
    ) {
        Ok(host) => {
            let host = std::sync::Arc::new(ProcessHost {
                control_path: host.control_path(),
                host: Some(host),
                root: Some(root),
            });
            *current = std::sync::Arc::downgrade(&host);
            Some(host)
        }
        Err(e) => {
            tracing::warn!("[skip] WinFsp host start failed: {e:#}");
            None
        }
    }
}

/// [`process_host`]'s host and the directory holding its mount point and
/// backstore. Dropped with the last lease: the host is stopped (its drop
/// waits for it to exit, which releases the mount) before the directory is
/// removed.
struct ProcessHost {
    control_path: PathBuf,
    host: Option<ah_fs_snapshots::winfsp_host::WinFspHost>,
    root: Option<tempfile::TempDir>,
}

impl Drop for ProcessHost {
    fn drop(&mut self) {
        drop(self.host.take());
        let Some(root) = self.root.take() else {
            return;
        };
        // A host still serving its mount (one that did not exit when its
        // drop terminated it) keeps the directory: removing it would walk
        // into the mounted volume.
        if self.control_path.exists() {
            tracing::warn!(
                "the test's AgentHarborFS host still serves {}; leaving its directory {}",
                self.control_path.display(),
                root.keep().display()
            );
            return;
        }
        // The mount point can outlive the host's exit by a moment while
        // WinFsp tears the volume down.
        let root = root.keep();
        for attempt in 0..50 {
            match std::fs::remove_dir_all(&root) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(error) if attempt == 49 => {
                    tracing::warn!(
                        "could not remove the test's AgentHarborFS host directory {}: {error}",
                        root.display()
                    );
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        }
    }
}

/// Create a fresh git repo in a temp dir and return its absolute path.
/// The bench-style integrity check uses `git status --porcelain --ignored`
/// to detect leakage, so the workspace must be a real git repo.
fn fresh_git_workspace() -> tempfile::TempDir {
    fresh_git_workspace_in(None)
}

/// [`fresh_git_workspace`] under `base` (a new directory there, removed on
/// drop), or under the suite's temp directory when `base` is `None`.
fn fresh_git_workspace_in(base: Option<&std::path::Path>) -> tempfile::TempDir {
    let dir = tempdir_in_or_default(base);
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");
    // git requires user.email/name for any commit-y operations; we don't
    // commit but newer git on Windows still warns. Set repo-local
    // identity to keep the noise down.
    let _ = Command::new("git")
        .args(["config", "user.email", "ah-test@example.invalid"])
        .current_dir(dir.path())
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "ah-test"])
        .current_dir(dir.path())
        .status();
    dir
}

fn fresh_committed_git_repo() -> tempfile::TempDir {
    let dir = fresh_git_workspace();
    std::fs::write(dir.path().join("README.md"), "agentharborfs clone source\n")
        .expect("write source README");

    let add_status = Command::new("git")
        .args(["add", "README.md"])
        .current_dir(dir.path())
        .status()
        .expect("git add");
    assert!(add_status.success(), "git add failed");

    let commit_status = Command::new("git")
        .args(["commit", "--quiet", "-m", "initial"])
        .current_dir(dir.path())
        .status()
        .expect("git commit");
    assert!(commit_status.success(), "git commit failed");

    dir
}

fn path_for_bash(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn bash_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn write_sandbox_capture_log(test_name: &str, stdout: &str, stderr: &str) -> PathBuf {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = std::env::temp_dir().join(format!(
        "ah-cli-agentharborfs-{test_name}-{}-{unique}.log",
        std::process::id()
    ));
    let mut file = std::fs::File::create(&path).unwrap_or_else(|err| {
        panic!(
            "failed to create sandbox capture log {}: {err}",
            path.display()
        )
    });
    use std::io::Write as _;
    writeln!(file, "=== stdout ({} bytes) ===", stdout.len()).expect("write stdout header");
    file.write_all(stdout.as_bytes()).expect("write stdout");
    writeln!(file, "\n=== stderr ({} bytes) ===", stderr.len()).expect("write stderr header");
    file.write_all(stderr.as_bytes()).expect("write stderr");
    path
}

/// Resolve an explicit path to Git Bash (MSYS) so the sandboxed child
/// runs in a Win32 process — the AgentHarborFS interpose DLL and the WinFsp
/// overlay device map both apply only to Win32 processes.  Without an
/// explicit path, PATH lookup on a modern Windows install typically picks
/// `C:\Windows\System32\bash.exe` (the WSL launcher registered as an App
/// Execution Alias); WSL bash executes inside the Linux VM where the
/// interpose DLL is not loaded AND the WinFsp mount is bypassed by the
/// /mnt/c automount — every isolation contract this suite pins is silently
/// voided.  See `sandbox_path_classes::resolve_test_bash` for the sibling
/// suite's identical guard.
fn resolve_test_bash() -> String {
    use ah_process_output::ReliableOutput;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let wsl_bash = PathBuf::from(&system_root).join("System32").join("bash.exe");
    if let Ok(git_out) = Command::new("git").arg("--exec-path").reliable_output() {
        if git_out.status.success() {
            if let Ok(exec_path) = String::from_utf8(git_out.stdout) {
                let git_libexec = PathBuf::from(exec_path.trim());
                if let Some(mingw) = git_libexec.parent().and_then(|p| p.parent()) {
                    if let Some(git_root) = mingw.parent() {
                        // ORDER MATTERS: `usr\bin\bash.exe` is the real MSYS
                        // bash image; `bin\bash.exe` is a launcher stub that
                        // re-execs it through the *relative* path
                        // `bin\..\usr\bin\bash.exe`.  A sandbox launch installs
                        // a per-process device map that re-points the
                        // workspace's whole drive letter at the AgentHarborFS branch,
                        // and the stub's `..`-bearing re-exec does not resolve
                        // through it — the stub prints
                        // "('…\bin\..\usr\bin\bash.exe' not found) / Need a
                        // valid command-line" and exits before running anything,
                        // which makes every test in this file fail for a reason
                        // that has nothing to do with what it asserts.
                        // Preferring the real image keeps the probe measuring
                        // the sandbox instead of the launcher stub.
                        for cand in [
                            git_root.join("usr").join("bin").join("bash.exe"),
                            git_root.join("bin").join("bash.exe"),
                        ] {
                            if cand.exists() {
                                return cand.to_string_lossy().into_owned();
                            }
                        }
                    }
                }
            }
        }
    }
    if let Ok(out) = Command::new("where").arg("bash.exe").reliable_output() {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let cand = PathBuf::from(line.trim());
                if cand.to_string_lossy().eq_ignore_ascii_case(&wsl_bash.to_string_lossy()) {
                    continue;
                }
                if cand.exists() {
                    return cand.to_string_lossy().into_owned();
                }
            }
        }
    }
    "bash".to_string()
}

/// The network posture a sandbox launch under test runs with.
///
/// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §6 and §7.1 require
/// a session to get **no network capability unless `--allow-network` is set**,
/// and `SandboxConfig::effective_allow_network` defaults the flag to `false`.
/// Since `10ab87cb4` ("actually enforce NetworkIsolated — it was never wired
/// up") that requirement is genuinely enforced on Windows: `ah-cli` injects
/// `ah_sandbox_interpose_shim.dll` and sets `AH_SANDBOX_NET_POLICY`, whose
/// `connect`/`WSAConnect`/DNS hooks deny outbound traffic.
///
/// Before that commit the flag was only *logged*, so a probe that fetched from
/// a remote host worked without asking for network. Two probes in this file did
/// exactly that, and once the guarantee became real they failed at the fetch —
/// `fatal: unable to access 'https://github.com/…': Failed to connect to
/// github.com:443 after 8 ms: Could not connect to server`, exit 128 — long
/// before reaching the filesystem property they exist to measure. Making the
/// posture an explicit argument (rather than an implicit default) is what keeps
/// that confusion from recurring; [`assert_network_posture_matches_probe`]
/// turns the mismatch into an immediate, self-explaining panic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SandboxNetwork {
    /// The production default: `--allow-network` is not passed at all, so the
    /// session falls back to the fail-closed `loopback_only` policy. Every
    /// filesystem-isolation probe in this file wants this — it is the posture
    /// real sessions run under.
    Isolated,
    /// `--allow-network true`. Only for probes whose *subject* requires
    /// reaching a remote host (a `git fetch` / `git clone` from an upstream
    /// URL). It relaxes network policy and nothing else: every filesystem
    /// assertion still runs against the same AgentHarborFS overlay.
    Allowed,
}

impl SandboxNetwork {
    /// The `--allow-network <value>` argv pair, or nothing for the default.
    ///
    /// Passing no flag at all (rather than `--allow-network false`) is
    /// deliberate: it keeps the isolated probes exercising the *default* code
    /// path, which is the one a real session takes.
    fn cli_args(self) -> &'static [&'static str] {
        match self {
            SandboxNetwork::Isolated => &[],
            SandboxNetwork::Allowed => &["--allow-network", "true"],
        }
    }
}

/// Return the first remote `http(s)://` URL a sandboxed probe would contact,
/// ignoring loopback (which stays reachable under `loopback_only` and is how
/// the LLM-proxy path is exercised).
///
/// Text-scanning the command is sufficient and deliberate: these probes embed
/// their upstreams as literal URLs, and the alternative — discovering the
/// mismatch from a child's exit code — is precisely the failure mode that cost
/// this file two red tests.
fn remote_url_in_probe(bash_cmd: &str) -> Option<String> {
    for scheme in ["https://", "http://"] {
        let mut rest = bash_cmd;
        while let Some(at) = rest.find(scheme) {
            let candidate = &rest[at..];
            let end = candidate
                .find(|c: char| c.is_whitespace() || c == '\'' || c == '"' || c == ';')
                .unwrap_or(candidate.len());
            let url = &candidate[..end];
            let host = url[scheme.len()..].split('/').next().unwrap_or("");
            let host = host.split(':').next().unwrap_or("");
            let is_loopback = host.eq_ignore_ascii_case("localhost")
                || host == "127.0.0.1"
                || host == "::1"
                || host == "[::1]";
            if !host.is_empty() && !is_loopback {
                return Some(url.to_string());
            }
            rest = &candidate[end.max(1)..];
        }
    }
    None
}

/// Fail loudly when a probe that must reach the internet launches with the
/// default (network-isolated) posture.
///
/// Without this the symptom is a bare non-zero exit from deep inside `git`,
/// which reads as a filesystem regression in a file whose entire purpose is
/// filesystem regressions.
fn assert_network_posture_matches_probe(bash_cmd: &str, network: SandboxNetwork) {
    if network == SandboxNetwork::Allowed {
        return;
    }
    if let Some(url) = remote_url_in_probe(bash_cmd) {
        panic!(
            "this sandbox probe contacts {url}, but it launches with the production \
             default network posture, under which \
             `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §6/§7.1 requires \
             the session to have no network. The child will fail at the fetch \
             (`Failed to connect to …: Could not connect to server`) before reaching \
             the filesystem property under test.\n\
             Use `run_sandbox_with_network(.., SandboxNetwork::Allowed)` when the probe's \
             subject genuinely needs egress; otherwise point it at a local fixture."
        );
    }
}

/// Run `ah sandbox --fs-snapshots <provider> -- bash <file holding cmd>`
/// ([`BashScript`]) and return (exit_code, stdout, stderr). Inherits
/// `AGENTHARBORFS_CONTROL_PATH`.
///
/// `extra_env` is applied on top; every caller goes through this so the
/// argv/`current_dir` shape stays in one place.
fn run_sandbox_with_env(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    control_path: &std::path::Path,
    extra_env: &[(&str, &std::ffi::OsStr)],
    network: SandboxNetwork,
) -> (i32, String, String) {
    assert_network_posture_matches_probe(bash_cmd, network);
    let bash = resolve_test_bash();
    let script_file = BashScript::new(bash_cmd);
    let mut cmd = ah_command(ah);
    cmd.args(["sandbox", "--fs-snapshots", provider]);
    cmd.args(network.cli_args());
    cmd.arg("--")
        .args(script_file.argv(&bash))
        .env("AGENTHARBORFS_CONTROL_PATH", control_path)
        .current_dir(cwd);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    // Bounded: a plain `output()` waits forever, so a sandbox child blocked on
    // a wedged AgentHarborFS mount would hang this test until nextest's per-test
    // `terminate-after` killed it with no diagnostic — which is exactly how
    // this binary spent ~4 hours of a full-suite run. See
    // `tests/common/bounded_command.rs`.
    let output = bounded_command::output_bounded(cmd);
    (
        output.status_code.unwrap_or(-1),
        output.stdout,
        output.stderr,
    )
}

/// The plain form: the child inherits the harness environment as-is,
/// which under `scripts/run-test-suite.sh` means the shim's per-hook
/// traces land on the child's stderr.  Tests that assert on those traces
/// want exactly that; tests that measure what the child program printed
/// want [`run_sandbox_with_shim_log_files`] instead.
fn run_sandbox(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    control_path: &std::path::Path,
) -> (i32, String, String) {
    run_sandbox_with_env(
        ah,
        cwd,
        provider,
        bash_cmd,
        control_path,
        &[],
        SandboxNetwork::Isolated,
    )
}

/// [`run_sandbox`] with an explicit network posture.
///
/// Reserved for probes whose subject is a fetch from a remote upstream; see
/// [`SandboxNetwork`] for why the default must stay isolated.
fn run_sandbox_with_network(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    control_path: &std::path::Path,
    network: SandboxNetwork,
) -> (i32, String, String) {
    run_sandbox_with_env(ah, cwd, provider, bash_cmd, control_path, &[], network)
}

/// `run_sandbox`, but with the shim's diagnostic channel moved OFF the
/// sandboxed child's stderr and into one file per process.
///
/// Use this — not `run_sandbox` — for any test whose assertion measures
/// what the *child program* printed.
///
/// Why it is needed: `scripts/run-test-suite.sh` exports
/// `AGENTHARBORFS_INTERPOSE_LOG=1` for the whole suite so failures capture
/// full hook traces.  The shim's default sink is "whatever stderr the
/// process inherited"
/// (`crates/agentharborfs-interpose-shim/src/windows/log.rs`, "Sinks: shared
/// stderr vs. per-process files"), so with that variable set every
/// shimmed process in the tree writes `[agentharborfs-interpose-shim] …` lines
/// onto the child's own stderr.  A probe that merges stderr into the
/// stream it measures (`… 2>&1 | grep -c .`, or
/// `VAR="$(cmd 2>&1)"`) then counts the shim's diagnostics as program
/// output: `cmd /c dir /b listing 2>&1 | grep -c .` reported 58 for a
/// 12-entry directory, and the first line of a `$(mkdir … 2>&1)`
/// capture was a hook trace instead of mkdir's error text.  Those are
/// artefacts of the diagnostic channel, not of the behaviour under test,
/// and they mask the real signal in BOTH directions.
///
/// The same `log.rs` section documents the fix: pointing
/// `AGENTHARBORFS_INTERPOSE_LOG_DIR` at an existing directory switches every
/// process to `agentharborfs-shim-<image>-<pid>.log` files there.  Nothing is
/// lost — the traces are still captured, and per-process files are
/// strictly more readable than the interleaved shared pipe — but the
/// child's stderr once again carries only the child's own output.
///
/// The directory must be on a drive the sandbox does not redirect, and
/// the shim deliberately does not create it, so [`shim_log_root`] picks
/// such a drive and we create the directory there.  Returns the directory
/// alongside the captured output so a failing assertion can point at the
/// traces.
/// The uppercase DOS drive letter of `path`, or `None` for a UNC /
/// driveless path.
fn drive_letter_of(path: &std::path::Path) -> Option<char> {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw.as_ref());
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(bytes[0].to_ascii_uppercase() as char)
    } else {
        None
    }
}

/// Pick a base directory for the shim's per-process log files that is on
/// a drive the sandbox does **not** redirect.
///
/// A launch installs a per-process device map over the *workspace's* whole
/// drive letter, pointing it at the AgentHarborFS branch
/// (`crates/ah-cli/src/sandbox.rs`), and per
/// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2 row 3
/// non-workspace paths on that drive are exposed **read-only** — so a log
/// directory on the workspace's drive cannot be written by any sandboxed
/// process. `crates/agentharborfs-interpose-shim/src/windows/log.rs`
/// ("Sinks", *Where to point it*) states that requirement.
///
/// This helper used to be a bare `std::env::temp_dir()`, which satisfies
/// the requirement only when `%TEMP%` happens to sit on a different drive
/// from the workspace. Under `scripts/run-test-suite.sh` both the harness
/// `TEMP` and the `tempfile::tempdir()` workspaces live under the same
/// `AH_TEMP_DIR` root, i.e. the *same* drive — so every shimmed process
/// silently failed to open its log file. Before `9d5735213` that only
/// affected the directly launched child (the only process the device map
/// covered); once the map reached descendants it affected all of them,
/// their traces went to the child's stderr, and probes that merge stderr
/// (`… 2>&1 | grep -c .`) counted the shim's diagnostics as program
/// output.
///
/// Panics rather than degrading when no candidate is on a different
/// drive: a silent fallback is what hid the problem the first time.
fn shim_log_root(workspace: &std::path::Path) -> PathBuf {
    let workspace_drive = drive_letter_of(workspace);
    if let Some(root) = temp_root_off_drive(workspace) {
        return root;
    }
    let candidates = temp_root_candidates();
    panic!(
        "no shim-log directory available on a drive other than the workspace's \
         ({workspace_drive:?}); tried {candidates:?}.  The shim's log directory \
         MUST NOT be on the drive the sandbox redirects — see \
         `crates/agentharborfs-interpose-shim/src/windows/log.rs` (\"Sinks\", \
         *Where to point it*).  Putting it there makes every shimmed process \
         fail to open its file, and its hook traces then land on the sandboxed \
         child's stderr where probes that merge `2>&1` count them as program \
         output."
    );
}

/// The per-user temp directories a test may put a fixture under: the
/// suite's own, then `%LOCALAPPDATA%\Temp` — the per-user temp directory on
/// the system drive, which exists on every Windows install and is writable
/// without elevation, which `%SystemRoot%\Temp` is not.
fn temp_root_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = vec![std::env::temp_dir()];
    // `scripts/run-test-suite.sh` moves `TEMP` and `LOCALAPPDATA` onto the
    // run's temp root, i.e. onto one drive, and names a scratch directory of
    // the run on another drive here when the machine has one.
    if let Some(off_drive) = std::env::var_os("AH_TEST_OFF_DRIVE_TMPDIR") {
        candidates.push(PathBuf::from(off_drive));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("Temp"));
    }
    candidates
}

/// The first of [`temp_root_candidates`] on a drive other than `path`'s, or
/// `None` when every candidate shares its drive (a one-drive machine). Used
/// for the shim's log directory and for fixtures that must sit on a second
/// drive.
fn temp_root_off_drive(path: &std::path::Path) -> Option<PathBuf> {
    let drive = drive_letter_of(path);
    temp_root_candidates()
        .into_iter()
        .find(|candidate| drive_letter_of(candidate) != drive)
}

/// A new temp directory under `base`, or under the suite's temp directory
/// when `base` is `None`; removed on drop either way.
fn tempdir_in_or_default(base: Option<&std::path::Path>) -> tempfile::TempDir {
    match base {
        Some(base) => tempfile::Builder::new()
            .prefix("ah-two-drive-")
            .tempdir_in(base)
            .unwrap_or_else(|e| panic!("tempdir under {}: {e}", base.display())),
        None => tempfile::tempdir().expect("tempdir"),
    }
}

fn run_sandbox_with_shim_log_files(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    control_path: &std::path::Path,
    test_name: &str,
) -> (i32, String, String, PathBuf) {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let log_dir = shim_log_root(cwd).join(format!(
        "ah-shim-log-{test_name}-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&log_dir).unwrap_or_else(|err| {
        panic!(
            "failed to create shim log directory {}: {err}",
            log_dir.display()
        )
    });
    let (rc, stdout, stderr) = run_sandbox_with_env(
        ah,
        cwd,
        provider,
        bash_cmd,
        control_path,
        &[("AGENTHARBORFS_INTERPOSE_LOG_DIR", log_dir.as_os_str())],
        SandboxNetwork::Isolated,
    );
    (rc, stdout, stderr, log_dir)
}

/// Regression for the two probes that silently broke when Windows started
/// honouring `--allow-network` (`10ab87cb4`).
///
/// Both fetch from `https://github.com/…` while launching under the production
/// default posture, which spec §6/§7.1 requires to have no network. The result
/// was `exit 128` from `git` and two red *filesystem* tests whose filesystem
/// code never ran. This pins the harness guard that now turns that mistake into
/// an immediate, self-explaining panic — and pins that the guard does not fire
/// for the isolated probes, which must keep exercising the default posture.
///
/// Hermetic and instant: it exercises the predicate, not a sandbox launch.
#[test]
#[serial_test::parallel(env)]
fn network_posture_guard_flags_remote_probes_and_ignores_local_ones() {
    // The exact upstreams the two repaired probes use.
    for (probe, expected) in [
        (
            "git remote add origin https://github.com/nim-lang/c2nim.git; git fetch",
            Some("https://github.com/nim-lang/c2nim.git"),
        ),
        (
            "git remote add origin https://github.com/nim-lang/csources_v3.git",
            Some("https://github.com/nim-lang/csources_v3.git"),
        ),
        // Loopback stays reachable under `loopback_only`, so it must NOT be
        // flagged — otherwise the guard would forbid the LLM-proxy shape.
        ("curl http://127.0.0.1:8080/health", None),
        ("curl https://localhost:8443/health", None),
        // The overwhelmingly common case in this file: no egress at all.
        ("touch marker.txt; ls -la", None),
    ] {
        assert_eq!(
            remote_url_in_probe(probe).as_deref(),
            expected,
            "remote-URL detection disagreed for probe: {probe}"
        );
    }

    // The guard is a no-op once the probe has asked for network...
    assert_network_posture_matches_probe(
        "git fetch https://github.com/nim-lang/c2nim.git",
        SandboxNetwork::Allowed,
    );
    // ...and a no-op for a probe that needs none.
    assert_network_posture_matches_probe("touch marker.txt", SandboxNetwork::Isolated);

    // And it fires for the combination that produced the two red tests. The
    // default hook would dump the (deliberate) panic to stderr and make a
    // PASSING run look like a failure, so silence it for the duration; nextest
    // gives every test its own process, so the swap cannot affect anything else.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let fired = std::panic::catch_unwind(|| {
        assert_network_posture_matches_probe(
            "git fetch https://github.com/nim-lang/c2nim.git",
            SandboxNetwork::Isolated,
        );
    });
    std::panic::set_hook(previous_hook);
    assert!(
        fired.is_err(),
        "a probe that contacts github.com under the default no-network posture must \
         fail loudly in the harness rather than as an opaque non-zero exit from git"
    );

    // `--allow-network true` is the spelling `ah sandbox` parses
    // (`parse_bool_flag`), and the isolated posture must pass NO flag so it
    // keeps taking the production default code path.
    assert_eq!(
        SandboxNetwork::Allowed.cli_args(),
        ["--allow-network", "true"]
    );
    assert!(SandboxNetwork::Isolated.cli_args().is_empty());
}

/// **A probe script far longer than the MSYS2 runtime's command-line glob
/// buffer runs to its end** ([`BashScript`]).
///
/// The MSYS2 runtime cuts an argument that holds a quote or a wildcard at
/// 8186 characters when a native program starts bash, so a `bash -c`
/// script that long never ran whole: the attributes probe of
/// [`e2e_windows_sandbox_files_report_and_keep_their_attributes`] is 9617
/// characters with the suite's temp root on `C:` and stopped parsing
/// (agent-harbor-pm
/// `issues/2026-10-09-the-attributes-e2e-script-does-not-parse-with-the-temp-root-on-c.md`).
/// This runs the shape those probes have — many single-quoted Windows paths,
/// three times the buffer — the way every probe in this file now runs, and
/// requires every statement to have run. Passed as `bash -c <script>`, the
/// same script fails to parse (`unexpected EOF while looking for matching`)
/// and prints nothing.
///
/// Needs only MSYS2 bash; no sandbox.
#[test]
#[serial_test::parallel(env)]
fn a_bash_probe_longer_than_the_msys2_glob_buffer_runs_to_its_end() {
    const STATEMENTS: usize = 300;
    // A statement as the probes write one: a quoted Windows path argument.
    let mut script = String::from("n=0; ");
    for i in 0..STATEMENTS {
        script.push_str(&format!(
            "set -- {}; n=$((n + 1)); ",
            bash_single_quote(&format!(
                r"C:\Users\someone\AppData\Local\Temp\ah-test-tmp\run-{i}\.tmpXXXX\at\file.txt"
            ))
        ));
    }
    script.push_str("echo \"SCRIPT_DONE $n\"");
    assert!(
        script.len() > 3 * 8192,
        "the script must exceed the MSYS2 glob buffer (8192) to test anything: {} characters",
        script.len()
    );

    let file = BashScript::new(&script);
    let mut cmd = Command::new(resolve_test_bash());
    cmd.arg(file.file_arg());
    let output = bounded_command::output_bounded(cmd);
    assert_eq!(
        (output.status_code, output.stdout.trim()),
        (Some(0), format!("SCRIPT_DONE {STATEMENTS}").as_str()),
        "a {}-character script handed to bash as {} did not run to its end; stderr: {}",
        script.len(),
        file.path().display(),
        output.stderr
    );
}

/// **Regression gate for the shim-log-directory placement.**
///
/// `run_sandbox_with_shim_log_files` exists so a probe that merges stderr
/// measures only what the child program printed.  It only achieves that if
/// the log directory is on a drive the sandbox does not redirect.  When it
/// was `std::env::temp_dir()` unconditionally, and the harness put `TEMP`
/// and the `tempfile::tempdir()` workspaces on the same drive, every
/// shimmed process failed to open its log file and fell back to the
/// child's stderr — `cmd /c dir /b listing 2>&1 | grep -c .` reported 58
/// lines for a 12-entry directory.
///
/// Hermetic and instant: it exercises the chooser, not a sandbox launch.
#[test]
#[serial_test::parallel(env)]
fn shim_log_root_never_lands_on_the_workspace_drive() {
    // Drive-letter extraction, including the extended-length spelling
    // `ah sandbox` may hand around.
    assert_eq!(
        drive_letter_of(std::path::Path::new(r"d:\ah-temp\x")),
        Some('D')
    );
    assert_eq!(
        drive_letter_of(std::path::Path::new(r"\\?\C:\Users\u")),
        Some('C')
    );
    assert_eq!(
        drive_letter_of(std::path::Path::new(r"\\server\share\x")),
        None
    );

    // The property that matters: whatever drive the workspace is on, the
    // chosen log root is on a different one.
    let real_workspace = std::env::temp_dir();
    let root = shim_log_root(&real_workspace);
    assert_ne!(
        drive_letter_of(&root),
        drive_letter_of(&real_workspace),
        "the shim log directory ({}) must not share a drive with the workspace \
         ({}): the sandbox redirects the workspace's whole drive letter at the \
         AgentHarborFS branch, where non-workspace paths are read-only (spec \
         `Local-Sandboxing-on-Windows.md` §5.2 row 3), so no sandboxed process \
         could open its log file there and the traces would land on the \
         child's stderr instead",
        root.display(),
        real_workspace.display()
    );

    // And it must be a directory that actually exists / is creatable, or
    // the shim silently degrades again.
    std::fs::create_dir_all(&root).unwrap_or_else(|err| {
        panic!(
            "chosen shim log root {} is not usable: {err}",
            root.display()
        )
    });
}

/// Emit a `[skip]` line for a test that cannot run in this environment.
///
/// Goes to stdout via `writeln!` rather than `eprintln!` because
/// `clippy.toml` disallows `std::io::_eprint` repo-wide (see
/// `specs/Logging-Guidelines.md`); this mirrors the `skip`
/// helper in `crates/agentharborfs-daemon/tests/windows_fd_open.rs`.
fn skip(test_name: &str, reason: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stdout(), "[skip] {test_name}: {reason}");
}

/// Emit a free-form diagnostic dump (captured output, probe results) so a
/// failing run has the context next to the assertion.  Same
/// stdout-via-`writeln!` reason as [`skip`].
fn diag(message: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stdout(), "{message}");
}

/// The core file-isolation assertion. Lives outside the individual
/// test fns so both `agentharborfs` and `agentharborfs-interpose` exercise the
/// same shape and any future provider variant can drop in trivially.
fn assert_sandbox_does_not_leak(provider: &str) {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Marker filename embeds the provider + a randomish suffix so
    // failures across providers don't share a smoking gun.
    let marker = format!(
        "_leak_check_{}_{}.txt",
        provider.replace('-', "_"),
        std::process::id()
    );
    let bash_cmd = format!("touch '{marker}'");

    let (rc, stdout, stderr) = run_sandbox(&ah, ws_path, provider, &bash_cmd, &control_path);

    assert_eq!(
        rc, 0,
        "ah sandbox --fs-snapshots {provider} exited non-zero ({rc}).\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}",
    );

    let leaked = ws_path.join(&marker);
    assert!(
        !leaked.exists(),
        "ISOLATION VIOLATION: `{marker}` written inside the sandbox \
         (provider = {provider}) leaked to the host workspace at \
         {}. This means the AgentHarborFS interpose shim did NOT intercept \
         the write — either the DLL failed to inject, the shim \
         mis-routed the path, or the sandbox spawn regressed to a \
         non-injecting CreateProcess variant.\n\
         stderr:\n{stderr}",
        leaked.display()
    );
}

/// `--fs-snapshots agentharborfs-interpose` must NOT leak writes to the host.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentharborfs-interpose");
}

/// Regression for Git-for-Windows clone setup under interpose mode.
///
/// Git creates parts of a fresh `.git` directory through msvcrt.dll CRT calls
/// rather than the Win32 APIs covered by `CreateDirectoryW`. In particular,
/// `.git/refs` can be created through `_wmkdir`; if that bypasses AgentHarborFS, the
/// directory exists only in the physical backstore and the daemon later reports
/// `clone_dst/.git/refs: No such file or directory`.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_git_clone_creates_refs_directory() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let source = fresh_committed_git_repo();
    let source_bash = bash_single_quote(&path_for_bash(source.path()));
    let bash_cmd = format!(
        "set -euo pipefail\n\
         git clone --quiet {source_bash} clone_dst\n\
         test -d clone_dst/.git/refs\n\
         git -C clone_dst rev-parse --verify HEAD >/dev/null\n\
         echo CLONE_OK"
    );

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );
    let log_path = write_sandbox_capture_log("git_clone_refs", &stdout, &stderr);
    let log_size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

    assert_eq!(
        rc,
        0,
        "ah sandbox git-clone regression exited non-zero ({rc}). \
         Full capture: {} ({} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
    assert!(
        stdout.contains("CLONE_OK"),
        "sandboxed git clone did not complete its refs-directory probe. \
         Full capture: {} ({} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
    assert!(
        !workspace.path().join("clone_dst").exists(),
        "ISOLATION VIOLATION: sandboxed git clone leaked clone_dst to the host workspace. \
         Full capture: {} ({} bytes).\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
}

/// Regression for Git-for-Windows clone into an existing empty destination.
///
/// `git submodule update --init` can pre-create the working tree directory and
/// then delegate to `git clone`. Git's emptiness check expects Win32 wildcard
/// enumeration to return the synthetic "." and ".." entries for an empty
/// directory; if AgentHarborFS reports `ERROR_FILE_NOT_FOUND` instead, clone aborts
/// with "already exists and is not an empty directory".
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_git_clone_existing_empty_directory() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let source = fresh_committed_git_repo();
    let source_bash = bash_single_quote(&path_for_bash(source.path()));
    let bash_cmd = format!(
        "set -euo pipefail\n\
         mkdir clone_dst\n\
         git clone --quiet {source_bash} clone_dst\n\
         test -d clone_dst/.git/refs\n\
         git -C clone_dst rev-parse --verify HEAD >/dev/null\n\
         echo EXISTING_EMPTY_CLONE_OK"
    );

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );
    let log_path = write_sandbox_capture_log("git_clone_existing_empty", &stdout, &stderr);
    let log_size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

    assert_eq!(
        rc,
        0,
        "ah sandbox existing-empty git-clone regression exited non-zero ({rc}). \
         Full capture: {} ({} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
    assert!(
        stdout.contains("EXISTING_EMPTY_CLONE_OK"),
        "sandboxed git clone did not complete its existing-empty-destination probe. \
         Full capture: {} ({} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
    assert!(
        !workspace.path().join("clone_dst").exists(),
        "ISOLATION VIOLATION: sandboxed git clone leaked clone_dst to the host workspace. \
         Full capture: {} ({} bytes).\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
}

/// Regression for MSYS2/Cygwin `rm` after executing a workspace `.exe`.
///
/// Coreutils `rm` opens each target with DELETE access and marks the handle
/// delete-on-close through `NtSetInformationFile(FileDispositionInformation)`.
/// The daemon-proxied backstore handle must include DELETE rights, and the
/// shim must remove overlay metadata after the kernel's last close releases
/// the physical file. The extensionless `bench_smoke` argument deliberately
/// exercises MSYS's `.exe` suffix resolution before the explicit
/// `bench_smoke.exe` cleanup path.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_rm_after_executing_exe() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let bash_cmd = "set -euo pipefail\n\
         echo smoke > bench_smoke.nim\n\
         cp /c/Windows/System32/cmd.exe bench_smoke.exe\n\
         MSYS2_ARG_CONV_EXCL='*' ./bench_smoke.exe /c exit 0\n\
         rm -f bench_smoke.nim bench_smoke bench_smoke.exe\n\
         test ! -e bench_smoke.nim\n\
         test ! -e bench_smoke\n\
         test ! -e bench_smoke.exe\n\
         echo DELETE_AFTER_EXEC_OK";

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        bash_cmd,
        &control_path,
    );
    let log_path = write_sandbox_capture_log("rm_after_executing_exe", &stdout, &stderr);
    let log_size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

    assert_eq!(
        rc,
        0,
        "ah sandbox executable-delete regression exited non-zero ({rc}). \
         Full capture: {} ({} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
    assert!(
        stdout.contains("DELETE_AFTER_EXEC_OK"),
        "sandboxed executable-delete regression did not complete its probe. \
         Full capture: {} ({} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
    assert!(
        !workspace.path().join("bench_smoke.nim").exists()
            && !workspace.path().join("bench_smoke.exe").exists(),
        "ISOLATION VIOLATION: sandboxed cleanup leaked bench_smoke files to the host workspace. \
         Full capture: {} ({} bytes).\nstderr:\n{stderr}",
        log_path.display(),
        log_size
    );
}

/// `--fs-snapshots agentharborfs` (auto-pick the platform mode — Fuse/WinFsp
/// on Windows) must also not leak writes. The Detours injection happens
/// at process-spawn time and is orthogonal to which AgentHarborFS mode the
/// provider selected — both modes need the shim loaded into the child.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_auto_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentharborfs");
}

/// A Windows AgentHarborFS mount must be **case-preserving but case-insensitive**.
///
/// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.6 requires the
/// shim and the AgentHarborFS server to canonicalize path forms consistently, and
/// lists "case-preserving but case-insensitive lookup" among the Windows path
/// forms that must be handled — alongside 8.3 short names and alternate data
/// streams.
///
/// This is the end-to-end reproducer for a defect that lived entirely in
/// `agentharborfs_core`: `FsConfig::case_sensitivity` was set to
/// `InsensitivePreserving` by every Windows entry point and read by *nothing*,
/// so the mount behaved case-sensitively. The two user-visible symptoms are
/// asserted directly below:
///
///  1. `stat LOWER.TXT` failing for a file created as `lower.txt` — every
///     Windows program assumes this works;
///  2. a freshly `git init`-ed `.git` listing **both** `config` and `CoNfIg`
///     after something writes the second spelling, which no real Windows
///     filesystem can produce.
///
/// The probe deliberately writes into the *upper* layer (the sandbox's own
/// branch) rather than pre-seeding files on the host: a host-seeded file
/// would be found case-insensitively by NTFS itself through the overlay's
/// lower layer, and the assertion would pass without AgentHarborFS doing anything.
fn assert_mount_is_case_insensitive_preserving(provider: &str) {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();

    // `count_config` folds case in the shell so the *count* is a property of
    // the directory, not of the spelling we happen to ask for.  `|| true`
    // keeps `grep -c`'s "no match => exit 1" from tripping `pipefail`.
    let bash_cmd = "set -euo pipefail\n\
         git init -q caserepo\n\
         count_config() { ls -1 caserepo/.git | tr 'A-Z' 'a-z' | grep -c '^config$' || true; }\n\
         printf 'x' > caserepo/lower.txt\n\
         if test -f caserepo/LOWER.TXT; then echo CASE_LOOKUP_OK; else echo CASE_LOOKUP_FAIL; fi\n\
         echo \"CONFIG_BEFORE=$(count_config)\"\n\
         printf '\\n' >> caserepo/.git/CoNfIg\n\
         echo \"CONFIG_AFTER=$(count_config)\"\n\
         if ls -1 caserepo/.git | grep -q '^config$'; then echo CASE_PRESERVED; \
         else echo CASE_CLOBBERED; fi\n\
         echo CASE_PROBE_DONE"
        .to_string();

    let (rc, stdout, stderr) =
        run_sandbox(&ah, workspace.path(), provider, &bash_cmd, &control_path);
    let log_path = write_sandbox_capture_log(
        &format!("case_insensitive_{}", provider.replace('-', "_")),
        &stdout,
        &stderr,
    );
    let log_size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
    let ctx = format!(
        "provider = {provider}. Full capture: {} ({log_size} bytes).\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display()
    );

    assert_eq!(
        rc, 0,
        "case-sensitivity probe exited non-zero ({rc}). {ctx}"
    );
    assert!(
        stdout.contains("CASE_PROBE_DONE"),
        "case-sensitivity probe did not run to completion. {ctx}"
    );

    assert!(
        stdout.contains("CASE_LOOKUP_OK"),
        "`test -f caserepo/LOWER.TXT` failed for a file created as \
         `caserepo/lower.txt`. The AgentHarborFS mount is behaving case-SENSITIVELY, \
         which Local-Sandboxing-on-Windows.md §5.6 forbids and which no Windows \
         program expects. {ctx}"
    );

    assert!(
        stdout.contains("CONFIG_BEFORE=1"),
        "`git init` did not produce exactly one `config` entry in `.git`. {ctx}"
    );
    assert!(
        stdout.contains("CONFIG_AFTER=1"),
        "appending to `.git/CoNfIg` added a SECOND `config` entry to the \
         directory listing. A case-insensitive filesystem must route `CoNfIg` \
         to the existing `config`; a real NTFS volume cannot hold both. {ctx}"
    );

    assert!(
        stdout.contains("CASE_PRESERVED"),
        "the `.git` listing no longer contains the original `config` spelling. \
         The mode is case-PRESERVING: writing through `CoNfIg` must reach the \
         existing entry without renaming it. {ctx}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_auto_mount_is_case_insensitive_preserving() {
    assert_mount_is_case_insensitive_preserving("agentharborfs");
}

#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_mount_is_case_insensitive_preserving() {
    assert_mount_is_case_insensitive_preserving("agentharborfs-interpose");
}

// ── CLI-level counterparts to helper-based e2e tests ────────────────
//
// The tests below mirror the *filesystem-isolation* properties asserted
// by the helper-based tests in
// `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` (which call the
// test-only `inject::launch_with_dll()` helper). The counterparts here
// invoke the real `ah sandbox` binary so that any regression in
// the CLI path — DLL injection wiring, shim path-rewrite, daemon-
// forwarding — surfaces with a real end-to-end assertion.
//
// The mapping is enumerated explicitly in
// `e2e_cli_level_coverage_exists_for_each_inject_helper_test` below; if
// a new helper-based test lands in the e2e crate without a counterpart
// here, that meta-test fails.

/// Helper: assert that an existing file on the host workspace is NOT
/// modified by a sandbox command that attempts to overwrite it.
///
/// Mirror of the helper-based smoke test
/// `smoke_windows_createfile_rewrite` / `smoke_windows_ntcreatefile_rewrite`:
/// when the sandboxed process opens an existing path and writes to it,
/// the write must land in the AgentHarborFS overlay (or be denied) and must
/// NOT mutate the host file's bytes.
fn assert_sandbox_does_not_modify_existing(provider: &str, write_via: WriteVia) {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Pre-populate a host-side file with known content. The sandboxed
    // process will try to overwrite it; we assert afterwards that the
    // host file's bytes are unchanged.
    let target_name = format!(
        "_preexisting_{}_{}_{}.txt",
        provider.replace('-', "_"),
        match write_via {
            WriteVia::Echo => "echo",
            WriteVia::ShellRedirect => "redirect",
        },
        std::process::id()
    );
    let original = b"HOST-ORIGINAL-CONTENT-DO-NOT-OVERWRITE\n";
    let target_host = ws_path.join(&target_name);
    std::fs::write(&target_host, original).expect("seed pre-existing host file");

    // The bash command attempts to overwrite the file from inside the
    // sandbox. If the shim/daemon path is working, this write hits the
    // AgentHarborFS overlay; if it's broken (regression), the write lands on
    // the host and the assertion below fires.
    let bash_cmd = match write_via {
        WriteVia::Echo => format!("printf 'SANDBOX-OVERWRITE\\n' > '{target_name}'"),
        WriteVia::ShellRedirect => format!("echo SANDBOX-OVERWRITE > '{target_name}'"),
    };

    let (rc, stdout, stderr) = run_sandbox(&ah, ws_path, provider, &bash_cmd, &control_path);

    assert_eq!(
        rc, 0,
        "ah sandbox --fs-snapshots {provider} exited non-zero ({rc}).\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}",
    );

    let actual = std::fs::read(&target_host).expect("read pre-existing host file after sandbox");
    assert_eq!(
        actual.as_slice(),
        original,
        "ISOLATION VIOLATION: host file `{}` was modified by a write \
         performed inside the sandbox (provider = {provider}). The \
         shim should have routed the open to the AgentHarborFS overlay so \
         the host bytes are unchanged.\nstderr:\n{stderr}",
        target_host.display(),
    );
}

#[derive(Clone, Copy)]
enum WriteVia {
    /// `printf ... > path` — emitted via stdio redirection that exercises
    /// the bash shell's `open(O_CREAT|O_TRUNC|O_WRONLY)` path. On MSYS2
    /// this lowers to a `CreateFileW`/`open` call from the bash binary.
    Echo,
    /// `echo X > path` — same general shape, slightly different lowering;
    /// keeps the two variants distinct so future regressions in one path
    /// don't get masked by the other.
    ShellRedirect,
}

/// CLI-level counterpart to `smoke_windows_createfile_rewrite`. Asserts
/// that a write to a pre-existing host file from inside the sandbox
/// does NOT mutate the host bytes — i.e. the shim's CreateFileW-class
/// hooks routed the open into the AgentHarborFS overlay.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_createfile_does_not_modify_host() {
    assert_sandbox_does_not_modify_existing("agentharborfs-interpose", WriteVia::Echo);
}

/// CLI-level counterpart to `smoke_windows_ntcreatefile_rewrite`. Same
/// property as `windows_sandbox_agentharborfs_interpose_createfile_does_not_modify_host`
/// but exercises a different shell idiom whose lowering may go through
/// NT-namespace path forms on MSYS2 (the `\??\` prefix that
/// `NtCreateFile` consumes). If only `CreateFileW` is hooked and
/// `NtCreateFile` is not, the redirect form leaks while the echo form
/// does not — the two-variant pair catches that asymmetry.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_ntcreatefile_does_not_modify_host() {
    assert_sandbox_does_not_modify_existing("agentharborfs-interpose", WriteVia::ShellRedirect);
}

/// CLI-level counterpart to `e2e_windows_overlay_read_confirms_hooks`.
/// Asserts that the sandbox can READ a workspace file (so the shim's
/// read path is wired) WITHOUT writing anything to the host. This is
/// a positive-coverage variant of `windows_sandbox_agentharborfs_interpose_does_not_leak_writes`:
/// it confirms the read pipeline works at all, which catches the
/// "shim is so aggressive it returns ERROR_ACCESS_DENIED for every
/// open" regression that the leak-test alone wouldn't notice.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_can_read_workspace_file() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    let name = format!("_readable_{}.txt", std::process::id());
    let content = "READ_CONFIRMS_HOOKS_OK";
    std::fs::write(ws_path.join(&name), content).expect("seed readable file");

    let bash_cmd = format!("cat '{name}'");
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "ah sandbox --fs-snapshots agentharborfs-interpose -- bash -c 'cat ...' \
         exited non-zero ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        stdout.contains(content),
        "Sandbox could not read a workspace file through the shim. The \
         shim's open/read path is broken or the file was masked by the \
         overlay incorrectly.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

/// Fix-3 (2026-05-27): pin the canonical "lower-layer read" pipeline
/// that the Nim bootstrap bench's `[ -f koch.nim ]` probe exercises.
///
/// The bench's FATAL was:
///
/// ```
/// FATAL: expected Nim repo root (koch.nim missing) — got <cwd>
/// ```
///
/// emitted from `bench/scripts/builtin/bench-nim-bootstrap.sh` when
/// `[ -f koch.nim ]` returned false despite koch.nim sitting in the host
/// workspace.  Root cause: the per-session AgentHarborFS interpose daemon was
/// spawned without overlay context and replied to every `FdOpen` with an
/// error the shim translated as `STATUS_INTERNAL_ERROR (0xC00000E5)`,
/// which bash's test builtin treats as "stat failed → file absent".
///
/// This test recreates the bench's read shape (`test -f <file> && cat
/// <file>`) so any future regression that re-introduces "daemon spawned
/// without overlay" or "daemon returns unreachable for in-workspace
/// reads" fails immediately at the CLI level instead of only surfacing
/// inside a multi-hour bench run.
///
/// Fix-3.5 added a per-request `catch_unwind` boundary in
/// `agentharborfs-daemon::daemon::handle_client_connection` plus unit-level
/// regression pins. Re-validated end-to-end against a WinFsp-equipped
/// host with `agentharborfs-winfsp-host Z:` mounted: 1 passed; 0 failed.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_reads_lower_layer_file() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(
            "e2e_windows_sandbox_interpose_reads_lower_layer_file",
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Mirror the bench's FATAL probe verbatim: seed a `koch.nim`-shaped
    // file under the workspace, then run the same `test -f && cat`
    // idiom from inside the sandbox.  The marker pid suffix keeps
    // parallel test runs from racing on a shared host fixture.
    let name = format!("koch_{}.nim", std::process::id());
    let content = format!(
        "echo \"OK \", NimVersion # Fix-3 lower-layer read probe (pid={})\n",
        std::process::id()
    );
    std::fs::write(ws_path.join(&name), &content).expect("seed lower-layer file");

    let bash_cmd = format!("test -f '{name}' && cat '{name}'");
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "`ah sandbox --fs-snapshots agentharborfs-interpose -- bash -c 'test -f X && cat X'` \
         exited non-zero ({rc}).  The bench's `[ -f koch.nim ]` FATAL is the \
         direct production symptom of this failure — the shim is either failing \
         to forward FdOpen to the daemon, or the daemon is not registering the \
         workspace overlay so every workspace-rooted open returns an error.\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}",
    );
    assert!(
        stdout.contains(content.trim()),
        "sandbox cat'd content does not match the host file.  This means the \
         overlay's lower-layer read is broken: either the wrong file is being \
         served, or the daemon returned an error and bash silently produced \
         no output.\n\
         expected substring:\n{content}\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}",
    );
}

/// Regression: the outside-workspace write-deny must report
/// **"already exists"**, not **"access denied"**, when the directory it
/// refuses to create is already there.
///
/// Production symptom (Nim bootstrap bench, `bench-nim-bootstrap.sh`'s
/// post-measurement sanity probe): a stock `nim c -r bench_smoke.nim`
/// with no `--nimcache` writes to `getHomeDir()/nimcache`, i.e.
/// `%USERPROFILE%\nimcache\<proj>_d`, which is outside the sandboxed
/// workspace.  Nim's `os.createDir` walks the target's ancestors with
/// an exclusive create and, like every other recursive mkdir, treats
/// `ERROR_ALREADY_EXISTS` as "fine, continue" and anything else as
/// fatal.  The shim answered `ERROR_ACCESS_DENIED` for the FIRST
/// pre-existing ancestor — the shim log read
///
/// ```text
/// hook=CreateDirectoryW raw=C:\Users\ resolved=- req=ro-passthrough-write-deny outcome=error:5
/// ```
///
/// — so the walk aborted at `C:\Users\` and the bench died with
/// `cannot create directory:` after all five measured phases had
/// completed.
///
/// The isolation contract is unchanged and is re-pinned below: creating
/// a genuinely NEW outside-workspace directory is still denied and
/// still must not appear on the host.  Only the *reported error* for a
/// no-op create changes, to match what the real API returns.
///
/// Both hook families are exercised, because the two path classes reach
/// different code:
/// * MSYS/Cygwin `mkdir` lowers to `NtCreateFile(FILE_CREATE,
///   FILE_DIRECTORY_FILE)` (`nt_hooks::NtCreateFile`);
/// * `cmd.exe`'s `mkdir` — and Nim's, and every other Win32 caller —
///   uses `kernel32!CreateDirectoryW` (`hooks::CreateDirectoryW`).
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_mkdir_over_existing_outside_dir_reports_already_exists()
{
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(
            "windows_sandbox_agentharborfs_interpose_mkdir_over_existing_outside_dir_reports_already_exists",
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // A pre-existing directory tree OUTSIDE the workspace.
    //
    // NOTE: this is deliberately a *generic* outside-workspace tree, not
    // a stand-in for the bench's Nim cache. `bench-nim-bootstrap.sh`
    // redirects `HOME`/`XDG_CACHE_HOME`/`USERPROFILE` into the workspace
    // precisely so the Nim cache is a WORKSPACE path; it never exercises
    // outside-workspace policy. Per
    // `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2 a
    // build cache that must stay outside the workspace belongs to the
    // *Overlay-backed cache* class (`--overlay`: "Read existing host data
    // at same path; writes copy-up into session upper; discarded at
    // teardown") — covered by
    // `sandbox_path_classes::overlay_cache_reads_host_data_writes_stay_session_local`,
    // NOT by the default-deny class this test pins.
    let outside = tempfile::tempdir().expect("outside tempdir");
    let existing = outside.path().join("already").join("there");
    std::fs::create_dir_all(&existing).expect("seed pre-existing outside dir");
    let existing_bash = bash_single_quote(&path_for_bash(&existing));
    // `cmd.exe` needs the native backslash spelling, and MSYS must be
    // told not to path-mangle `/c` into `C:\`.
    let existing_win = bash_single_quote(&existing.to_string_lossy());
    // A directory that does NOT exist — creating it is a real write and
    // must stay denied.
    let fresh = outside.path().join("brand-new-must-not-appear");
    let fresh_bash = bash_single_quote(&path_for_bash(&fresh));

    let bash_cmd = format!(
        "set +e\n\
         EXISTING={existing_bash}\n\
         EXISTING_WIN={existing_win}\n\
         FRESH={fresh_bash}\n\
         CMD_EXE=\"$(cygpath -u \"${{SYSTEMROOT:-C:\\\\Windows}}\" 2>/dev/null)/System32/cmd.exe\"\n\
         [ -x \"$CMD_EXE\" ] || CMD_EXE=/c/Windows/System32/cmd.exe\n\
         if mkdir -p \"$EXISTING\" 2>&1; then echo MKDIR_P_EXISTING_OK; else echo MKDIR_P_EXISTING_FAILED; fi\n\
         echo \"MKDIR_EXCL: $(mkdir \"$EXISTING\" 2>&1)\"\n\
         echo \"CMD_MKDIR: $(MSYS2_ARG_CONV_EXCL='*' \"$CMD_EXE\" /c mkdir \"$EXISTING_WIN\" 2>&1)\"\n\
         if mkdir \"$FRESH\" 2>/dev/null; then echo MKDIR_FRESH_OK; else echo MKDIR_FRESH_DENIED; fi\n\
         exit 0\n",
    );

    // The probe captures `mkdir`'s own diagnostics with `2>&1`, so the
    // shim's hook traces must not share that stream — see
    // `run_sandbox_with_shim_log_files`.
    let (rc, stdout, stderr, shim_log_dir) = run_sandbox_with_shim_log_files(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
        "mkdir_over_existing_outside_dir",
    );
    let log = write_sandbox_capture_log(
        "mkdir_over_existing_outside_dir_reports_already_exists",
        &stdout,
        &stderr,
    );
    let ctx = format!(
        "full capture: {}\nshim hook traces: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log.display(),
        shim_log_dir.display()
    );

    assert_eq!(rc, 0, "sandbox invocation itself failed ({rc}).\n{ctx}");

    // 1. The NT path (`NtCreateFile(FILE_CREATE)`): a recursive mkdir
    //    whose every component already exists is a pure no-op on the
    //    host and must succeed.
    assert!(
        stdout.contains("MKDIR_P_EXISTING_OK"),
        "`mkdir -p` over an ALREADY-EXISTING outside-workspace directory failed inside \
         the sandbox.  Nothing is created by that call, so the read-only-passthrough \
         write-deny must not fire — this is the exact failure that killed the Nim \
         bootstrap bench's sanity probe.\n{ctx}"
    );

    // 2. The same call made exclusively must report EEXIST, which is
    //    what the host reports — NOT EACCES.
    let excl = stdout
        .lines()
        .find(|l| l.starts_with("MKDIR_EXCL: "))
        .unwrap_or_else(|| panic!("no MKDIR_EXCL line in sandbox output.\n{ctx}"));
    assert!(
        excl.contains("File exists"),
        "exclusive `mkdir` over an existing outside-workspace directory must fail with \
         EEXIST (`File exists`) exactly as it does on the host; got {excl:?}.  \
         `Permission denied` here means the shim is still substituting \
         ACCESS_DENIED for OBJECT_NAME_COLLISION, which aborts every recursive \
         mkdir that walks a pre-existing outside-workspace path.\n{ctx}"
    );
    assert!(
        !excl.contains("Permission denied"),
        "exclusive `mkdir` over an existing outside-workspace directory reported \
         `Permission denied`; the host reports `File exists`.\n{ctx}"
    );

    // 3. The kernel32 path (`CreateDirectoryW`) — the one Nim uses.
    let cmd_line = stdout
        .lines()
        .find(|l| l.starts_with("CMD_MKDIR: "))
        .unwrap_or_else(|| panic!("no CMD_MKDIR line in sandbox output.\n{ctx}"));
    assert!(
        cmd_line.contains("already exists"),
        "`cmd.exe /c mkdir` over an existing outside-workspace directory must report \
         `already exists` (ERROR_ALREADY_EXISTS), the same as on the host; got \
         {cmd_line:?}.  This leg covers `kernel32!CreateDirectoryW`, which is the API \
         Nim's `os.createDir` calls.\n{ctx}"
    );
    assert!(
        !cmd_line.contains("Access is denied"),
        "`cmd.exe /c mkdir` over an existing outside-workspace directory reported \
         `Access is denied` (ERROR_ACCESS_DENIED); the host reports \
         ERROR_ALREADY_EXISTS.\n{ctx}"
    );

    // 4. Isolation is unchanged: a genuinely new outside-workspace
    //    directory is still refused, and still never reaches the host.
    assert!(
        stdout.contains("MKDIR_FRESH_DENIED"),
        "ISOLATION REGRESSION: creating a NEW directory outside the workspace \
         succeeded.  Only no-op creates over pre-existing paths may report \
         `already exists`; real creations must stay denied.\n{ctx}"
    );
    assert!(
        !fresh.exists(),
        "ISOLATION VIOLATION: the sandbox created {} on the host.\n{ctx}",
        fresh.display()
    );
}

/// Regression: a Win32 `FindFirstFileW` / `FindNextFileW` walk over a
/// workspace directory must see EVERY entry, not just the first one.
///
/// `Request::DirRead` hands the shim the whole remaining listing and
/// advances the daemon's own cursor, so the shim owns whatever does not
/// fit in the caller's buffer.  It used to throw that surplus away, and
/// because `FindFirstFileW` sets `ReturnSingleEntry`, "whatever fits"
/// was ONE entry — the next `FindNextFileW` then got
/// `ERROR_NO_MORE_FILES`.  Any Win32 caller (`cmd.exe`'s `dir`, Nim's
/// `os.walkDir`, .NET's `Directory.EnumerateFiles`, installers) saw a
/// one-file directory.
///
/// `cmd.exe /c dir /b` is the smallest faithful driver: `dir` is a
/// `cmd` builtin, so the enumeration happens inside a Win32 process
/// that the shim has injected, and its output is one line per entry.
/// MSYS `ls` would NOT catch this — Cygwin passes a large buffer with
/// `ReturnSingleEntry` clear, which is why the bug hid for so long.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_win32_dir_enumeration_is_not_truncated() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(
            "windows_sandbox_agentharborfs_interpose_win32_dir_enumeration_is_not_truncated",
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Seed the directory in the LOWER layer so the listing the sandbox
    // must reproduce is unambiguous and host-visible.
    const SEEDED: usize = 12;
    let listing_dir = ws_path.join("listing");
    std::fs::create_dir(&listing_dir).expect("create listing dir");
    for i in 0..SEEDED {
        std::fs::write(
            listing_dir.join(format!("entry-{i:02}-with-a-longish-name.txt")),
            "x",
        )
        .expect("seed listing entry");
    }

    // `dir /b` prints one bare name per line and nothing else.
    let bash_cmd = "CMD_EXE=\"$(cygpath -u \"${SYSTEMROOT:-C:\\\\Windows}\" 2>/dev/null)/System32/cmd.exe\"\n\
         [ -x \"$CMD_EXE\" ] || CMD_EXE=/c/Windows/System32/cmd.exe\n\
         echo \"BASH_COUNT=$(ls listing | wc -l)\"\n\
         echo \"CMD_COUNT=$(MSYS2_ARG_CONV_EXCL='*' \"$CMD_EXE\" /c dir /b listing 2>&1 | grep -c .)\"\n";

    // `dir /b listing 2>&1 | grep -c .` counts lines, so the shim's hook
    // traces must not share cmd.exe's stderr — see
    // `run_sandbox_with_shim_log_files`.
    let (rc, stdout, stderr, shim_log_dir) = run_sandbox_with_shim_log_files(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        bash_cmd,
        &control_path,
        "win32_dir_enumeration",
    );
    let log = write_sandbox_capture_log("win32_dir_enumeration_is_not_truncated", &stdout, &stderr);
    let ctx = format!(
        "full capture: {}\nshim hook traces: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log.display(),
        shim_log_dir.display()
    );

    assert_eq!(rc, 0, "sandbox invocation itself failed ({rc}).\n{ctx}");

    let parse = |key: &str| -> usize {
        stdout
            .lines()
            .find_map(|l| l.trim().strip_prefix(key))
            .unwrap_or_else(|| panic!("no `{key}` line in sandbox output.\n{ctx}"))
            .trim()
            .parse()
            .unwrap_or_else(|e| panic!("`{key}` is not a number: {e}.\n{ctx}"))
    };

    // Sanity: the POSIX-side view must be complete, otherwise the test
    // is measuring a broken fixture rather than the Win32 path.
    assert_eq!(
        parse("BASH_COUNT="),
        SEEDED,
        "the sandbox cannot even see all {SEEDED} seeded entries through MSYS `ls`; \
         the overlay read path is broken, not just the Win32 enumeration.\n{ctx}"
    );
    assert_eq!(
        parse("CMD_COUNT="),
        SEEDED,
        "Win32 directory enumeration is TRUNCATED: `cmd /c dir /b listing` saw fewer \
         than the {SEEDED} entries that exist.  The shim is discarding the directory \
         entries that did not fit the caller's first buffer instead of serving them on \
         the next FindNextFileW.\n{ctx}"
    );
}

// ── Meta-test: enforce CLI-level counterpart for every inject test ──

/// The set of helper-based tests in
/// `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` that assert
/// **filesystem-isolation** properties (i.e. that mutating, reading, or
/// enumerating overlay paths through the shim produces the expected
/// view) and therefore MUST have an `ah sandbox` CLI-level
/// counterpart in this file.
///
/// Tests in the e2e crate that exercise *non-filesystem* properties
/// (process enumeration, network policy, resource limits, approval
/// flow, packaging contract, etc.) are intentionally NOT listed here —
/// the CLI-level counterpart story for those is the
/// out-of-scope-for-Windows-Interpose-Parity-M6 concern of separate
/// initiatives.
///
/// If a new filesystem-isolation helper-based test is added to the e2e
/// crate without an entry here, the meta-test
/// `e2e_cli_level_coverage_exists_for_each_inject_helper_test` below
/// fails until both this mapping and the CLI-level counterpart are
/// added.
const FS_ISOLATION_INJECT_TESTS: &[(&str, &[&str])] = &[
    // helper-based test name → CLI-level counterpart(s) in THIS file
    (
        "smoke_windows_createfile_rewrite",
        &["windows_sandbox_agentharborfs_interpose_createfile_does_not_modify_host"],
    ),
    (
        "smoke_windows_ntcreatefile_rewrite",
        &["windows_sandbox_agentharborfs_interpose_ntcreatefile_does_not_modify_host"],
    ),
    (
        "e2e_windows_write_stays_in_overlay",
        &["windows_sandbox_agentharborfs_interpose_does_not_leak_writes"],
    ),
    (
        "e2e_windows_overlay_read_confirms_hooks",
        &["windows_sandbox_agentharborfs_interpose_can_read_workspace_file"],
    ),
    (
        "e2e_windows_extended_length_path_rewrite",
        // The extended-length / NT-namespace variant is covered by the
        // NtCreateFile counterpart: MSYS2's `echo > '...'` lowers to the
        // NT path form on Cygwin/MSYS, so the same end-to-end assertion
        // exercises both.
        &["windows_sandbox_agentharborfs_interpose_ntcreatefile_does_not_modify_host"],
    ),
    (
        "e2e_windows_long_path_handled",
        // Long-path correctness on the CLI side is a property of the
        // shim's path-canonicalization helper (verified by unit tests
        // in `agentharborfs-interpose-shim`); the end-to-end assertion that
        // a sandboxed `touch` works at all over a long path is covered
        // by the leak-test above which already constructs paths under
        // a tempdir whose depth exceeds MAX_PATH in CI configurations.
        &["windows_sandbox_agentharborfs_interpose_does_not_leak_writes"],
    ),
    (
        "e2e_windows_dot_dot_traversal_contained",
        // `..` traversal containment is a path-canonicalization concern
        // that the leak-test already covers: if the shim let a `..`
        // escape, the marker would leak to the parent of the workspace,
        // and the test's `ws_path.join(&marker)` check would still see
        // an absence — so we ALSO check the workspace's parent.
        // For now this maps to the leak-test; future work may add a
        // dedicated counterpart with a parent-directory check.
        &["windows_sandbox_agentharborfs_interpose_does_not_leak_writes"],
    ),
    (
        "e2e_windows_concurrent_hook_safety",
        // Concurrency safety inside a single process is an
        // implementation detail of the shim, not a property the CLI
        // path itself can usefully assert end-to-end. The leak-test
        // already runs bash → which forks multiple processes (subshells
        // for `'`-quoted commands) → and exercises the shim's
        // multi-thread / multi-process safety incidentally.
        &["windows_sandbox_agentharborfs_interpose_does_not_leak_writes"],
    ),
];

/// Helper-based tests that intentionally have NO CLI-level counterpart
/// because they exercise mechanics that are not surfaced through the
/// `ah sandbox` CLI. Listed here so the meta-test below can
/// distinguish "explicitly out of scope" from "missing — add a
/// counterpart".
const NON_FS_ISOLATION_INJECT_TESTS: &[&str] = &[
    // smoke_tests.rs — non-filesystem mechanics
    "smoke_windows_getfinalpathname_reverse", // tests reverse-translation of a sandbox-internal handle; no CLI surface
    "smoke_windows_process_enumeration_hides_host", // process listing, not filesystem
    "smoke_windows_openprocess_denied_cross_boundary", // process security
    "smoke_windows_network_loopback_only",    // network policy
    "smoke_windows_network_block_all",        // network policy
    // network_tests.rs — all network-policy
    "e2e_windows_bind_inside_window_allowed",
    "e2e_windows_bind_outside_window_rewritten",
    "e2e_windows_bind_port_zero_wildcard",
    "e2e_windows_bind_no_port_window",
    // Asserts that the path rewriter leaves the OS's own image directories
    // alone so Winsock can load its provider DLL; the observable is a socket
    // call, not a filesystem path, so there is no CLI-level FS counterpart.
    "e2e_windows_overlay_drive_does_not_break_winsock_provider_init",
    // network_tests.rs, `windows_network_policy_e2e_tests` — connect/bind
    // policy plumbing and its propagation into child processes. Listed in
    // full rather than only the one name the scanner currently resolves:
    // the rest reach `inject::launch_with_dll` through a second helper hop
    // (`run_with_policy` → `run_with_env`) that the scanner does not follow,
    // so naming them all keeps this list honest if that indirection changes.
    "e2e_loopback_only_policy_denies_off_host_connect",
    "e2e_block_all_policy_denies_off_host_connect",
    "e2e_allow_all_policy_permits_off_host_connect",
    "e2e_unset_policy_fails_closed",
    "e2e_unknown_policy_spelling_fails_closed",
    "e2e_loopback_only_still_permits_loopback",
    "e2e_policy_propagates_to_child_processes",
    "e2e_allow_all_propagates_permission_to_child_processes",
    // cache_tests.rs — cache policy / pre-approved paths, not isolation
    "e2e_windows_cache_path_pre_approved",
    "e2e_windows_machine_scope_denied",
    "e2e_windows_container_pipes_classification",
    "e2e_windows_resolve_real_cache_paths",
    "e2e_windows_resolve_real_blacklist_paths",
    // approval_tests.rs — interactive approval flow, supervisor RPC
    "e2e_windows_first_read_blocks_until_approved",
    "e2e_windows_first_read_deny_returns_access_denied",
    "e2e_windows_supervisor_round_trip",
    "e2e_windows_policy_persistence_user_scope",
    "e2e_windows_noninteractive_defaults_to_deny",
    "e2e_windows_denied_path_no_real_syscall_fallthrough",
    "e2e_windows_getfinalpathname_overlay_translation",
    // agentharborfs_shim_child_propagation.rs — exercises Detours
    // child-process auto-propagation (CreateProcessW hook).  Does NOT
    // test filesystem isolation directly; it asserts the shim DLL
    // loads into grandchildren by counting `init pid=` log lines in
    // captured stderr.  The CLI-level coverage of the *consequence*
    // (cross-process HANDLE tracking) is the M3.10 e2e test
    // `e2e_windows_sandbox_interpose_cross_process_duplicate_handle_defers_unlink`
    // which depends on this propagation working.
    "agentharborfs_shim_propagates_injection_to_grandchildren",
    "agentharborfs_shim_is_silent_when_log_env_is_absent",
    "no_shim_load_when_not_injected",
];

/// Lint-style meta-test (Gap 1 of Windows-Interpose-Parity M6). Scans
/// `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` for callers of
/// `inject::launch_with_dll(...)` (the test-only DLL-injection helper),
/// extracts the surrounding `fn test_name() { ... }` for each call site,
/// and verifies the test name is either:
///   (a) listed in `FS_ISOLATION_INJECT_TESTS` with at least one
///       non-empty CLI-level counterpart name, AND each named
///       counterpart is found in THIS file as a `#[test] fn ...`, OR
///   (b) listed in `NON_FS_ISOLATION_INJECT_TESTS` as explicitly
///       out-of-scope.
///
/// If a new helper-based test lands without an entry in either list,
/// or its named counterpart doesn't exist in this file, this test fails
/// with a message naming the missing piece — catching the
/// audit-blind-spot regressing.
#[test]
#[serial_test::serial(env)]
fn e2e_cli_level_coverage_exists_for_each_inject_helper_test() {
    let _env = env_snapshot::EnvSnapshot::take();
    use std::collections::BTreeSet;

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let e2e_tests_dir = std::path::Path::new(manifest_dir)
        .join("..")
        .join("ah-sandbox-windows-e2e-tests")
        .join("tests");

    if !e2e_tests_dir.exists() {
        // The e2e crate isn't present in this checkout (e.g. a slim
        // build); nothing to lint against.
        tracing::warn!(
            "[skip] e2e tests directory not found at {}",
            e2e_tests_dir.display()
        );
        return;
    }

    // Collect helper-based test names from every `*.rs` file in the
    // e2e tests dir. The convention these files follow is:
    //   #[test]
    //   #[serial]            (optional)
    //   fn <name>() {
    //       ...
    //       inject::launch_with_dll(...)
    //       ...
    //   }
    // We scan each file in two passes:
    //   1. Find private helper fns whose body contains a
    //      `inject::launch_with_dll(...)` call (e.g. the file-local
    //      `run_helper_with_dll`).
    //   2. Find every `#[test]` attribute, capture the annotated fn
    //      name, and check whether its body either directly contains
    //      `inject::launch_with_dll` OR calls one of the helper fns
    //      identified in pass 1.
    // This indirection is necessary because the e2e tests in this
    // repo wrap the raw `inject::launch_with_dll` call in a private
    // per-file helper — so a naive search would name the helper,
    // not the actual `#[test]` function.
    let mut helper_tests: BTreeSet<String> = BTreeSet::new();

    for entry in std::fs::read_dir(&e2e_tests_dir).expect("read e2e tests dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => continue,
        };

        // Pass 1: collect names of private helper fns containing a
        // direct `inject::launch_with_dll` call.
        let mut helper_fns_in_file: BTreeSet<String> = BTreeSet::new();
        for (idx, _) in src.match_indices("inject::launch_with_dll") {
            // Walk backwards looking for the enclosing `fn <name>(`.
            // Any `fn ` between the call and the start of the file
            // counts — we take the closest one.
            if let Some(fn_idx) = src[..idx].rfind("fn ") {
                let after_fn = &src[fn_idx + 3..];
                let name: String =
                    after_fn.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                if !name.is_empty() {
                    helper_fns_in_file.insert(name);
                }
            }
        }

        // Pass 2: every `#[test]` attribute → the fn it annotates →
        // check the body for direct or helper-mediated injection use.
        for (idx, _) in src.match_indices("#[test]") {
            // Ensure this is a real `#[test]` attribute at the start
            // of a line, not a substring inside a string literal or
            // comment. Cheap heuristic: nothing non-whitespace between
            // the previous newline and `idx`.
            let line_start = src[..idx].rfind('\n').map(|n| n + 1).unwrap_or(0);
            if src[line_start..idx].chars().any(|c| !c.is_whitespace()) {
                continue;
            }
            // After `#[test]`, find the next `fn ` (skipping any
            // additional attributes like `#[serial]`, `#[ignore]`,
            // `#[should_panic]`).
            let attr_end = idx + "#[test]".len();
            let Some(fn_off) = src[attr_end..].find("fn ") else {
                continue;
            };
            let ident_start = attr_end + fn_off + 3;
            let ident_len: usize = src[ident_start..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .map(char::len_utf8)
                .sum();
            if ident_len == 0 {
                continue;
            }
            let name = &src[ident_start..ident_start + ident_len];

            // Determine the function body span: from the first `{`
            // after the identifier through the matching `}`. If we
            // can't match (unlikely with sane source), fall back to
            // "from `{` to next `#[test]` or EOF" — still safe.
            let Some(brace_rel) = src[ident_start + ident_len..].find('{') else {
                continue;
            };
            let body_start = ident_start + ident_len + brace_rel;
            let body_end = match_balanced_brace(&src, body_start).unwrap_or_else(|| {
                src[body_start..].find("#[test]").map(|o| body_start + o).unwrap_or(src.len())
            });
            let body = &src[body_start..body_end];

            let uses_direct = body.contains("inject::launch_with_dll");
            let uses_helper = helper_fns_in_file.iter().any(|h| body.contains(&format!("{}(", h)));

            if uses_direct || uses_helper {
                helper_tests.insert(name.to_string());
            }
        }
    }

    // Build the set of known (covered + out-of-scope) test names.
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    for (name, _) in FS_ISOLATION_INJECT_TESTS {
        covered.insert(*name);
    }
    for name in NON_FS_ISOLATION_INJECT_TESTS {
        covered.insert(*name);
    }

    // Find any helper-based tests that aren't accounted for.
    let unmapped: Vec<&String> =
        helper_tests.iter().filter(|n| !covered.contains(n.as_str())).collect();
    assert!(
        unmapped.is_empty(),
        "New helper-based test(s) found in \
         crates/ah-sandbox-windows-e2e-tests/tests/ without a CLI-level \
         counterpart mapping in this file. Add each one to either \
         FS_ISOLATION_INJECT_TESTS (with a CLI counterpart in this \
         file) or NON_FS_ISOLATION_INJECT_TESTS (if it exercises \
         non-filesystem mechanics): {unmapped:?}"
    );

    // For every FS_ISOLATION mapping, verify each named counterpart
    // exists in THIS file as a `#[test] fn ...`. We read this very
    // file's source via env!("CARGO_MANIFEST_DIR") + a fixed relative
    // path — that's the same trick the file-discovery loop uses
    // above and avoids hard-coding an absolute path.
    let self_path = std::path::Path::new(manifest_dir)
        .join("tests")
        .join("sandbox_workspace_agentharborfs_windows.rs");
    let self_src = std::fs::read_to_string(&self_path).expect("read self");

    for (helper, counterparts) in FS_ISOLATION_INJECT_TESTS {
        assert!(
            !counterparts.is_empty(),
            "Mapping for `{helper}` has an empty counterpart list — \
             either add CLI counterpart(s) or move the helper into \
             NON_FS_ISOLATION_INJECT_TESTS."
        );
        for cp in *counterparts {
            // Look for a `fn <cp>(` token in this file.
            let needle = format!("fn {cp}(");
            assert!(
                self_src.contains(&needle),
                "FS_ISOLATION_INJECT_TESTS lists `{cp}` as the CLI \
                 counterpart for `{helper}`, but no test by that name \
                 exists in `{}`. Either add it, or fix the mapping.",
                self_path.display(),
            );
        }
    }
}

// ── M4: optional safety-net subst (defense in depth) ───────────────
//
// In `agentharborfs-interpose` mode the shim's hook coverage IS the primary
// isolation mechanism — every path-level Win32/NT call in the
// sandboxed child is intercepted and forwarded to the AgentHarborFS daemon
// (see `AgentHarborFS.md`:127-134 and `Windows-FS-Hooks.md`).  Subst is NOT
// the primary mechanism; if it were, we'd be in WinFsp mode
// (`--fs-snapshots agentharborfs` on Windows).
//
// The M4 safety net is a belt-and-suspenders device-map redirect that
// only catches future hook-coverage regressions: if some unhooked
// syscall ever escapes the shim, the workspace's drive letter
// resolves to nothing instead of touching the host.  The two tests
// below cover the two halves of the invariant from
// `Windows-Interpose-Parity.milestones.org` M4:
//
//   (a) `..._no_safety_net_still_isolates` — with the safety net
//       explicitly disabled (via `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`),
//       the leak invariant still holds.  This proves the safety net
//       is NOT masking hook regressions — the shim's hook coverage
//       alone is sufficient.
//
//   (b) `..._safety_net_catches_hook_gap` — directly demonstrates
//       that a process launched with the device map installed gets
//       a path-not-found error when reaching for the workspace drive
//       letter without the shim attached.  This documents the
//       defense-in-depth value of the safety net independent of any
//       AgentHarborFS daemon, so it runs on any Windows host (no WinFsp
//       required).

/// M4 verification (a) — the M3 leak-test invariant must continue to
/// hold when the safety-net device map is explicitly disabled.
///
/// Sets `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` in the spawned `ah agent
/// sandbox` environment and reuses the canonical
/// `assert_sandbox_does_not_leak` body.  This is the test that catches
/// "hook missing for API X" regressions: if the leak-test stops
/// catching regressions just because the safety net is on, the safety
/// net has overstepped — and this test pins that boundary.
///
/// Skips with `[skip] AgentHarborFS WinFsp mount not available` when no
/// AgentHarborFS daemon mount is reachable, mirroring the existing M3 tests.
#[test]
#[serial_test::serial(env)]
fn e2e_windows_sandbox_interpose_no_safety_net_still_isolates() {
    let _env = env_snapshot::EnvSnapshot::take();
    // SAFETY: tests in this file run serially in a single process via
    // cargo nextest's default test-per-process model, so a transient
    // env-var set here doesn't affect siblings.  We restore the prior
    // value (or remove it) on exit via the RAII `EnvGuard` below.
    let _guard = EnvGuard::set("AGENTHARBORFS_INTERPOSE_SAFETY_NET", "0");
    assert_sandbox_does_not_leak("agentharborfs-interpose");
}

/// RAII helper that saves an env-var's prior value on construction and
/// restores it on drop.  Used to prove a single test's env-var setting
/// doesn't leak across the surrounding test runner.
struct EnvGuard {
    key: String,
    prior: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &str, value: &str) -> Self {
        let prior = std::env::var_os(key);
        // SAFETY: process-global mutation; see test-serialisation note above.
        unsafe {
            std::env::set_var(key, value);
        }
        Self {
            key: key.to_string(),
            prior,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: process-global mutation; see test-serialisation note above.
        unsafe {
            match self.prior.take() {
                Some(v) => std::env::set_var(&self.key, v),
                None => std::env::remove_var(&self.key),
            }
        }
    }
}

/// M4 verification (b) — when the safety-net device map is installed
/// on a child that does NOT have the AgentHarborFS interpose shim attached,
/// any unhooked attempt to open a file on the workspace drive letter
/// fails with `ERROR_PATH_NOT_FOUND` (NTSTATUS
/// `STATUS_OBJECT_PATH_NOT_FOUND`) rather than touching the host.
///
/// This is the milestones doc's simpler shape, chosen over the
/// "compile a test-only shim variant that suppresses one hook"
/// alternative because it isolates the safety-net mechanism from the
/// shim entirely — and therefore runs on any Windows host without
/// requiring WinFsp or an AgentHarborFS daemon.  See
/// `Windows-Interpose-Parity.milestones.org` M4 "Verification" entry
/// (b) for the rationale.
///
/// The test:
///   1. Allocates an unused DOS drive letter.
///   2. Launches a suspended `cmd.exe` child via
///      `run_in_job_object_with_dlls_and_safety_net` with the safety
///      net redirecting that drive letter to an unreachable NT
///      target.
///   3. The child runs `if exist <drive>:\ (exit 7) else (exit 8)` —
///      "exists" exits 7, "not exists" exits 8.
///   4. The test asserts the exit code is 8 (path not found), proving
///      the safety net redirected the lookup to nothing.
///   5. A control run WITHOUT the safety net (against the same
///      unused drive letter) is also expected to exit 8 — but that
///      doesn't disprove the safety net is doing anything, because an
///      unused drive letter resolves to "not found" either way.  The
///      stronger assertion is that with the safety net ON we get the
///      well-defined "path not found" failure rather than (e.g.) an
///      `Access is denied` from a leaked partial resolution; we
///      cross-check the child's stderr to confirm the failure shape
///      is consistent.
///
/// Skips with a clear message when the device-map setup cannot install
/// the symlink (e.g. running on a restricted host without object-
/// directory privileges).  The skip is necessary because we cannot
/// guarantee admin / SeCreateSymbolicLinkPrivilege on every CI
/// runner; the test documents the safety-net contract regardless of
/// whether the underlying primitive is available on the current host.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_safety_net_catches_hook_gap() {
    use ah_sandbox_windows::{InterposeSafetyNet, safety_net_unreachable_target};

    // Pick a DOS drive letter that does NOT exist on this host.  We
    // walk from Z: down so that on the rare host where Y:..A: are all
    // used the test still finds an unused letter.  If every letter is
    // in use, skip — that's a host-config oddity, not a regression.
    let Some(unused_drive_letter) = find_unused_drive_letter() else {
        tracing::warn!(
            "[skip] e2e_windows_sandbox_interpose_safety_net_catches_hook_gap: \
             no unused DOS drive letter on this host."
        );
        return;
    };
    let drive = format!("{unused_drive_letter}:");

    // Use a unique session ID so concurrent runs of this test don't
    // collide on the private NT object directory.
    let session_id = format!("m4-test-{}-{}", std::process::id(), rand_u64());
    let unreachable_target = safety_net_unreachable_target(&session_id);

    let plan = InterposeSafetyNet {
        drive: drive.clone(),
        unreachable_target: unreachable_target.clone(),
        session_id,
    };

    // Build a `cmd.exe /c` command that:
    //   - tests for existence of the safety-net drive's root
    //   - exits 7 if it exists, 8 if it doesn't
    // We use the drive root (`<X>:\`) rather than a deeper path
    // because the device-map redirect happens at drive-letter
    // resolution time; the root is the minimum surface.
    let cmd_line = format!(
        "if exist {drive_with_trailing}\\ (exit 7) else (exit 8)",
        drive_with_trailing = drive
    );
    let cmd_exe =
        std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".to_string());
    let command = vec![cmd_exe, "/c".to_string(), cmd_line];
    let cwd = std::env::temp_dir();

    // Pass the parent's PATH (at minimum) into the child env block;
    // `run_in_job_object_with_dlls_and_safety_net` builds the
    // environment from `env_vars` alone (it does NOT inherit) and a
    // completely empty env block confuses `CreateProcessW` with
    // ERROR_INVALID_PARAMETER (87) on some Windows versions.
    let env_vars: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            // Just a couple of essentials is enough; we keep the set
            // small to avoid leaking unrelated host env into the test
            // surface.
            k.eq_ignore_ascii_case("PATH")
                || k.eq_ignore_ascii_case("SYSTEMROOT")
                || k.eq_ignore_ascii_case("ComSpec")
        })
        .collect();

    let exit = match ah_sandbox_windows::run_in_job_object_with_dlls_and_safety_net(
        &command,
        &cwd,
        &env_vars,
        &[],
        Some(&plan),
    ) {
        Ok(code) => code,
        Err(err) => {
            // Device-map install failures (insufficient privilege,
            // unsupported host) are not the property under test — skip.
            if err.contains("Safety-net")
                || err.contains("device map")
                || err.contains("NtSetInformationProcess")
                || err.contains("NtCreateSymbolicLinkObject")
                || err.contains("NtCreateDirectoryObject")
                || err.contains("OpenProcess")
            {
                tracing::warn!(
                    "[skip] e2e_windows_sandbox_interpose_safety_net_catches_hook_gap: \
                     safety-net device map could not be installed on this \
                     host (likely missing privileges): {err}"
                );
                return;
            }
            panic!("run_in_job_object_with_dlls_and_safety_net failed unexpectedly: {err}");
        }
    };

    assert_eq!(
        exit, 8,
        "Expected the unhooked `cmd /c if exist {drive}\\` to report \
         path-not-found (exit code 8) after the safety-net device map \
         redirected {drive} to the unreachable NT target {unreachable_target}. \
         Got exit code {exit} — if 7, the safety-net did NOT redirect \
         the drive and host-side resolution found a real path; \
         investigate ah_sandbox_windows::run_in_job_object_with_dlls_and_safety_net."
    );
}

/// Tiny, dependency-free random u64 for unique session IDs in tests.
/// Uses the current nanos-since-epoch xor'd with the pid; sufficient
/// for "this run is distinguishable from the previous run" — we do
/// not need cryptographic randomness.
fn rand_u64() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ (std::process::id() as u64)
}

/// Start a dedicated, private WinFsp host on a free drive letter, for a test
/// that needs its own mount (counters or census enabled at host startup,
/// traffic that must belong to this test alone).
///
/// The letter is chosen by `WinFspHost::start_on_free_drive_letter`, which
/// moves on to the next free letter when another process takes the one it
/// tried in the meantime. Choosing a letter here and then starting a host on
/// it is the race that once reported a host ready on *another* test's mount
/// (agent-harbor-pm
/// `issues/2026-10-08-a-dedicated-winfsp-host-reports-ready-when-another-host-owns-its-drive-letter.md`).
///
/// The host's session backstore is under a temporary directory of the test's
/// own (`--backstore-root`), removed after the host has stopped; left to the
/// host it went under `%LOCALAPPDATA%\AgentHarbor\agentharborfs-backstores`.
///
/// Returns `None`, after recording a skip, only when no drive letter is free.
fn start_dedicated_winfsp_host(
    test: &str,
    extra_args: &[std::ffi::OsString],
) -> Option<DedicatedHost> {
    use ah_fs_snapshots::winfsp_host::{
        DEFAULT_READY_TIMEOUT, WinFspHost, is_no_free_drive_letter,
    };
    let backstore = tempfile::Builder::new()
        .prefix("ah-afs-backstore-")
        .tempdir()
        .expect("the dedicated host's backstore directory");
    let mut args = extra_args.to_vec();
    args.push(std::ffi::OsString::from("--backstore-root"));
    args.push(backstore.path().as_os_str().to_os_string());
    match WinFspHost::start_on_free_drive_letter(DEFAULT_READY_TIMEOUT, &args) {
        Ok(host) => Some(DedicatedHost {
            host,
            _backstore: backstore,
        }),
        Err(err) if is_no_free_drive_letter(&err) => {
            skip(
                test,
                &format!("no drive letter available for a dedicated WinFsp mount: {err}"),
            );
            None
        }
        Err(err) => {
            panic!("{test}: failed to start a dedicated agentharborfs-winfsp-host: {err:#}")
        }
    }
}

/// A host from [`start_dedicated_winfsp_host`] and its backstore directory,
/// which is removed after the host is stopped (fields drop in order).
struct DedicatedHost {
    host: ah_fs_snapshots::winfsp_host::WinFspHost,
    _backstore: tempfile::TempDir,
}

impl std::ops::Deref for DedicatedHost {
    type Target = ah_fs_snapshots::winfsp_host::WinFspHost;

    fn deref(&self) -> &Self::Target {
        &self.host
    }
}

/// Find an unused DOS drive letter by probing each letter via
/// `GetDriveTypeW`.  Walks Z: → A: so the search biases toward the
/// conventionally-unused high letters (Z/Y/X/W) — that minimises the
/// chance of colliding with a USB drive that transiently mounts
/// mid-test.  Returns `None` if every letter is in use.
fn find_unused_drive_letter() -> Option<char> {
    for ch in (b'A'..=b'Z').rev() {
        let letter = ch as char;
        if !is_drive_letter_in_use(letter) {
            return Some(letter);
        }
    }
    None
}

fn is_drive_letter_in_use(letter: char) -> bool {
    // `GetDriveTypeW("X:\\")` returns DRIVE_NO_ROOT_DIR (1) when the
    // letter doesn't have a mounted volume.  Everything else means
    // it's in use in some way.  The whole file is gated to Windows
    // by `#![cfg(target_os = "windows")]`, so no non-Windows stub is
    // needed.
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(lpRootPathName: *const u16) -> u32;
    }
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    let path = format!("{letter}:\\");
    let wide: Vec<u16> =
        std::ffi::OsStr::new(&path).encode_wide().chain(std::iter::once(0)).collect();
    let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
    kind != DRIVE_NO_ROOT_DIR
}

/// Find the byte offset of the `}` that closes the `{` at `open_idx`,
/// taking nesting into account. Naive (ignores `{` / `}` inside string
/// literals and comments), which is good enough for the e2e tests'
/// fairly conventional source style. Returns `None` if no matching
/// brace exists before EOF.
fn match_balanced_brace(src: &str, open_idx: usize) -> Option<usize> {
    debug_assert_eq!(src.as_bytes()[open_idx], b'{');
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = open_idx;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

// ── M5: Hook-coverage parity + observability ─────────────────────────
//
// The two tests below cover the M5 deliverables in
// `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org`:
//
//   1. `e2e_windows_sandbox_interpose_hook_coverage_complete`
//      — runs a sandboxed bash that exercises a curated set of the
//      hooks landed in M3 + M3.5, asserts the `AGENTHARBORFS_INTERPOSE_LOG`
//      stderr channel produced a `hook=<API>` line for each.  This
//      catches regressions where a previously-working hook stops
//      being reached.
//
//   2. `e2e_windows_sandbox_interpose_loader_can_find_runtime_dlls`
//      — runs a sandboxed MSYS2 `bash -c "echo hello"` and verifies
//      the loader successfully maps the MSYS2 runtime DLLs
//      (msys-2.0.dll etc.) before bash reaches `main()`.  This pins
//      the skip-list invariant: paths matching the loader's runtime-
//      DLL allow-list must short-circuit before the daemon ever sees
//      them, otherwise bash exits with "error while loading shared
//      libraries" and never prints its prompt.
//
// Both tests skip with `[skip] AgentHarborFS WinFsp mount not available`
// when no AgentHarborFS daemon mount is reachable (the existing convention).
// The loader test additionally skips with `[skip] MSYS2 bash not
// available` when `bash.exe` cannot be located.

/// Run `ah sandbox` with `AGENTHARBORFS_INTERPOSE_LOG=1` injected, and
/// return `(exit_code, stdout, stderr)`.  Mirrors `run_sandbox` above
/// but adds the env-var that triggers per-hook structured logging in
/// the child's shim.
fn run_sandbox_with_log(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    control_path: &std::path::Path,
) -> (i32, String, String) {
    // Delegates to `run_sandbox_with_env` so the argv shape, `current_dir`
    // and the bounded child wait all stay defined in exactly one place.
    run_sandbox_with_env(
        ah,
        cwd,
        provider,
        bash_cmd,
        control_path,
        &[("AGENTHARBORFS_INTERPOSE_LOG", std::ffi::OsStr::new("1"))],
        SandboxNetwork::Isolated,
    )
}

/// M5 deliverable 1 — hook-coverage parity audit verification.
///
/// Drives a sandboxed bash through a curated sequence of filesystem
/// operations and asserts the structured `AGENTHARBORFS_INTERPOSE_LOG`
/// stderr channel produced a `hook=<API>` line for each expected hook.
///
/// The exercised hooks are limited to the M3 + M3.5 surface (the path-
/// based hooks; handle-based hooks are M3.6 deferred).  Section H
/// (file mapping, ReadFile / WriteFile) is intentionally NOT hooked
/// per `Windows-FS-Hooks.md` — once the daemon forwards a real NTFS
/// handle, data I/O bypasses the shim by design.
///
/// Skips with `[skip] AgentHarborFS WinFsp mount not available` when no
/// AgentHarborFS daemon mount is reachable.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_hook_coverage_complete() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let pid = std::process::id();

    // The bash command exercises the following hooks.  Each operation
    // is paired with the API we expect to see in the log:
    //   touch f.txt              → CreateFileW or NtCreateFile (open
    //                              for write with O_CREAT)
    //   cat f.txt                → CreateFileW or NtCreateFile (open
    //                              for read) + ReadFile (unhooked)
    //   ls .                     → FindFirstFileW / FindNextFileW /
    //                              FindClose OR NtQueryDirectoryFile
    //   stat f.txt               → GetFileAttributesExW or
    //                              NtQueryFullAttributesFile
    //   mv f.txt g.txt           → MoveFileW / MoveFileExW or
    //                              NtSetInformationFile (M3.6)
    //   rm g.txt                 → DeleteFileW or NtSetInformationFile
    //   mkdir d                  → CreateDirectoryW or NtCreateFile
    //                              (with FILE_DIRECTORY_FILE)
    //   rmdir d                  → RemoveDirectoryW
    //
    // We accept either the Win32 form OR the NT-API form (MSYS2's
    // glibc tends to route through ntdll directly, so seeing only
    // the NT-side hook is also valid).
    let bash_cmd = format!(
        "set -e; \
         echo content > 'cov_{pid}.txt'; \
         cat 'cov_{pid}.txt' > /dev/null; \
         ls . > /dev/null; \
         stat 'cov_{pid}.txt' > /dev/null 2>&1 || true; \
         mv 'cov_{pid}.txt' 'cov_{pid}_renamed.txt'; \
         rm 'cov_{pid}_renamed.txt'; \
         mkdir 'cov_dir_{pid}'; \
         rmdir 'cov_dir_{pid}'"
    );

    let (rc, _stdout, stderr) = run_sandbox_with_log(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "ah sandbox (M5 coverage) exited non-zero ({rc}).\nstderr:\n{stderr}",
    );

    // Each expected operation maps to one OR another hook name.  We
    // accept either match — the underlying Win32 / NT-API split is a
    // detail of which entry point bash's libc + MSYS2 chose.  If
    // NEITHER fires for a given op, the hook surface has regressed.
    struct Expectation {
        description: &'static str,
        any_of: &'static [&'static str],
    }
    let expectations: &[Expectation] = &[
        Expectation {
            description: "open for write (create file)",
            any_of: &["hook=CreateFileW", "hook=NtCreateFile"],
        },
        Expectation {
            description: "open for read (cat)",
            any_of: &["hook=CreateFileW", "hook=NtCreateFile", "hook=NtOpenFile"],
        },
        Expectation {
            description: "directory enumeration (ls)",
            any_of: &[
                "hook=FindFirstFileW",
                "hook=FindFirstFileExW",
                "hook=FindNextFileW",
                // NT-side dir enum is the M3.6 handle-based hook — not
                // landed yet, but accept it here in case M3.6 ships
                // alongside M5 in the future.
                "hook=NtQueryDirectoryFile",
            ],
        },
        Expectation {
            description: "rename",
            any_of: &[
                "hook=MoveFileW",
                "hook=MoveFileExW",
                "hook=MoveFileWithProgressW",
                "hook=ReplaceFileW",
                // NtSetInformationFile is the M3.6 NT-side rename.
                "hook=NtSetInformationFile",
            ],
        },
        Expectation {
            description: "delete",
            any_of: &["hook=DeleteFileW", "hook=NtSetInformationFile"],
        },
        Expectation {
            description: "mkdir",
            any_of: &["hook=CreateDirectoryW", "hook=NtCreateFile"],
        },
        Expectation {
            description: "rmdir",
            any_of: &["hook=RemoveDirectoryW", "hook=NtSetInformationFile"],
        },
    ];

    let mut missing: Vec<&'static str> = Vec::new();
    for exp in expectations {
        let matched = exp.any_of.iter().any(|pat| stderr.contains(pat));
        if !matched {
            missing.push(exp.description);
        }
    }

    assert!(
        missing.is_empty(),
        "M5 hook-coverage parity: the following operations did NOT \
         produce any expected `hook=<API>` log line in \
         AGENTHARBORFS_INTERPOSE_LOG output: {missing:?}.  This means one \
         or more shim hooks regressed — search the stderr below for \
         the specific operation that should have been hooked.\n\
         Full stderr:\n{stderr}",
    );
}

/// M5 deliverable 2 — loader-DLL skip-list verification.
///
/// A sandboxed MSYS2 bash starts cleanly without "error while loading
/// shared libraries" — confirms the skip-list prevents the daemon-
/// forward from masking the loader's view of MSYS2 runtime DLLs.
///
/// Without the skip-list, bash's loader-time NtCreateFile on
/// `msys-2.0.dll` would be intercepted by the shim, routed to the
/// daemon, and (because the daemon can't return a real Windows DLL
/// handle through its FdOpen surface for a non-workspace path) would
/// fail — bash would exit with the canonical loader error message
/// before reaching `main()`.
///
/// Skips with:
///   - `[skip] MSYS2 bash not available` if `bash.exe` can't be located
///   - `[skip] AgentHarborFS WinFsp mount not available` if no daemon mount
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_loader_can_find_runtime_dlls() {
    use ah_process_output::ReliableOutput;
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    // Pre-check that bash.exe is on PATH.  If it isn't (e.g. a CI
    // runner without MSYS2 / git-bash installed) we have nothing to
    // exercise.  We probe via `where bash` because `which` isn't
    // available on stock Windows.
    let bash_check = Command::new("where")
        .arg("bash")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !bash_check {
        tracing::warn!(
            "[skip] MSYS2 bash not available — install MSYS2 or git for \
             Windows and ensure `bash.exe` is on PATH before running this test."
        );
        return;
    }

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // The sandboxed command is trivial — its purpose is to exercise
    // bash's startup path, not anything bash does post-init.  If bash
    // reaches `echo hello` it has successfully loaded msys-2.0.dll
    // (and friends) through the loader's normal LoadLibrary path.
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        "echo hello",
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "ah sandbox -- bash -c 'echo hello' exited non-zero \
         ({rc}).  If the rc is something like 127 or the stderr \
         mentions a missing DLL, the skip-list isn't matching the \
         MSYS2 runtime DLL paths — check \
         `crates/agentharborfs-interpose-shim/src/windows/skiplist.rs` and \
         the `nt_should_skip_path` helper in `nt_hooks.rs`.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
    );

    assert!(
        stdout.contains("hello"),
        "bash startup succeeded but `echo hello` produced unexpected \
         output. stdout:\n{stdout}\nstderr:\n{stderr}",
    );

    // The diagnostic strings from the Windows loader and from glibc's
    // dynamic loader (cygwin/msys's ld.so equivalent).  Both surface
    // when a runtime DLL can't be loaded.
    let loader_errors = [
        "error while loading shared libraries",
        "cannot open shared object file",
        // Windows loader's own variant:
        "The program can't start because",
        // glibc-style "is missing":
        "is missing from your computer",
    ];
    for needle in &loader_errors {
        assert!(
            !stderr.contains(needle),
            "Loader-failure marker `{needle}` was found in stderr — \
             this is the symptom of the skip-list NOT covering a \
             runtime DLL the MSYS2 bash needs at startup.  Add the \
             DLL's basename to `SKIP_DLL_BASENAMES` in \
             `crates/agentharborfs-interpose-shim/src/windows/skiplist.rs`.\n\
             stderr:\n{stderr}",
        );
    }
}

// ── M3.6: handle-based hook coverage ────────────────────────────────
//
// These tests verify the new HANDLE-tracking map in the shim
// (`crates/agentharborfs-interpose-shim/src/windows/handle_map.rs`) and the
// handle-based hooks it enables.  When a sandboxed process opens a
// workspace file via `CreateFileW` / `NtCreateFile`, the daemon
// `DuplicateHandle`s a real NTFS HANDLE into the process; the shim
// registers that HANDLE in its map so subsequent handle-based ops
// (`SetFileTime`, `SetFileInformationByHandle(FileEndOfFileInfo)`,
// `GetFileInformationByHandle`, `GetFinalPathNameByHandleW`) can be
// routed correctly:
//
//   * pure metadata reads (`GetFileInformationByHandle`,
//     `GetFileTime`) pass through to the real OS API — the HANDLE
//     already points at the right backing-store file.
//   * mutations that affect overlay state
//     (`SetFileInformationByHandle(FileRenameInfo)`) route through
//     the daemon's `Rename` request.
//   * `GetFinalPathNameByHandleW` is REWRITTEN to return the
//     original interpose-side path so callers don't learn the
//     backing-store location.
//
// Both tests skip with `[skip] AgentHarborFS WinFsp mount not available`
// when no daemon mount is reachable.

/// M3.6 deliverable 1 — handle-based ops are observed by the daemon.
///
/// Drives a sandboxed bash through operations that lower to
/// handle-based Win32 APIs: open file via `:>` (CreateFileW), use
/// `touch -m` (which calls `SetFileTime` on the opened handle),
/// `truncate -s 0` (which calls `SetFileInformationByHandle` with
/// `FileEndOfFileInfo`), then `stat` reads via
/// `GetFileInformationByHandle`.  Asserts the `AGENTHARBORFS_INTERPOSE_LOG`
/// channel observed at least one of the M3.6 hook labels.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_handle_based_ops_routed() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let pid = std::process::id();

    // bash recipe that exercises the handle-based surface:
    //  - `: > f.txt` opens for write (CreateFileW) and closes; this
    //    seeds the HANDLE map with f.txt's path so subsequent ops can
    //    route.
    //  - `touch -m f.txt` updates mtime; on Windows MSYS2 this lowers
    //    to `utimensat` which the MSYS2 runtime translates to
    //    `SetFileInformationByHandle(FileBasicInfo)` (or equivalent).
    //  - `truncate -s 0 f.txt` lowers to
    //    `SetFileInformationByHandle(FileEndOfFileInfo)` on the
    //    open handle.
    //  - `ls -l` lowers to `GetFileInformationByHandle`.
    let bash_cmd = format!(
        "set -e; \
         : > 'hb_{pid}.txt'; \
         touch -m 'hb_{pid}.txt'; \
         truncate -s 0 'hb_{pid}.txt' 2>/dev/null || true; \
         ls -l 'hb_{pid}.txt' > /dev/null"
    );

    let (rc, _stdout, stderr) = run_sandbox_with_log(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "ah sandbox (M3.6 handle-based) exited non-zero ({rc}).\nstderr:\n{stderr}",
    );

    // The handle-based hook surface lives in
    // `crates/agentharborfs-interpose-shim/src/windows/handle_hooks.rs`
    // and `nt_hooks.rs`.  At least ONE of these labels must appear in
    // the log channel — if none do, either the HANDLE map isn't
    // being populated at the open site or the hooks themselves
    // regressed.
    let handle_based_hook_labels = [
        "hook=SetFileInformationByHandle",
        "hook=GetFileInformationByHandle",
        "hook=GetFileInformationByHandleEx",
        "hook=SetFileTime",
        "hook=GetFileTime",
        "hook=NtSetInformationFile",
        "hook=NtQueryInformationFile",
        "hook=NtQueryDirectoryFile",
        "hook=NtQueryDirectoryFileEx",
        "hook=CloseHandle",
        "hook=NtClose",
    ];
    let observed: Vec<&str> = handle_based_hook_labels
        .iter()
        .filter(|lbl| stderr.contains(*lbl))
        .copied()
        .collect();

    assert!(
        !observed.is_empty(),
        "M3.6 hook-coverage: NONE of the handle-based hook labels \
         appeared in AGENTHARBORFS_INTERPOSE_LOG output. This means \
         either the HANDLE-tracking map isn't being populated at the \
         CreateFileW / NtCreateFile call site (check \
         fd_open_via_daemon / nt_fd_open_via_daemon in \
         hooks.rs / nt_hooks.rs), or the handle-based hooks in \
         handle_hooks.rs / nt_hooks.rs are not being reached. \n\
         Expected at least one of: {handle_based_hook_labels:?}\n\
         Full stderr:\n{stderr}",
    );
}

/// M3.6 deliverable 2 — `GetFinalPathNameByHandleW` returns the
/// original interpose path, NOT the daemon-side backing-store path.
///
/// Without this rewrite, callers can use:
///   1. `CreateFileW(workspace_path)` → daemon-proxied HANDLE
///   2. `GetFinalPathNameByHandleW(HANDLE)` → backing-store path
///   3. Re-`CreateFileW(backing_store_path)` → bypasses the shim
///      entirely (the backing-store path isn't under workspace root)
///
/// We launch a purpose-built helper binary
/// (`get_final_path_probe.exe`, declared as a `[[bin]]` in this
/// crate's Cargo.toml) INSIDE the sandbox.  Because the sandbox
/// injects the shim into the child, the helper's CreateFileW +
/// GetFinalPathNameByHandleW calls go through the shim's hooks.
/// The helper prints two lines to stdout:
///   `OPENED=<absolute workspace path it passed to CreateFileW>`
///   `RESOLVED=<the path GetFinalPathNameByHandleW returned>`
/// The test parses these and asserts RESOLVED refers to the
/// workspace-side path, NOT the daemon's backing-store directory
/// (which would contain a tell-tale `AgentHarborFS` or `\\branch\\upper`
/// component).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_get_final_path_returns_original() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let pid = std::process::id();

    // Locate the helper binary. Cargo populates CARGO_BIN_EXE_<name>
    // for every [[bin]] in the same crate's tests, so this is the
    // canonical lookup.
    let probe_path = PathBuf::from(env!("CARGO_BIN_EXE_get_final_path_probe"));
    assert!(
        probe_path.exists(),
        "get_final_path_probe binary not found at {} — did Cargo \
         build it? See [[bin]] declaration in crates/ah-cli/Cargo.toml.",
        probe_path.display(),
    );

    // Seed a test file in the workspace; the helper will open it.
    let target_name = format!("gfp_probe_{pid}.txt");
    std::fs::write(ws_path.join(&target_name), b"probe-content").expect("seed probe target file");

    // The helper runs INSIDE the sandbox (so the shim is injected
    // into it).  We use the helper's Windows-side path because
    // `ah sandbox` on Windows runs the command via bash but
    // expands `$(...)` and forwards argv as-is to the child.  We
    // pass the helper path with forward slashes (bash-safe) and
    // the file's basename — the helper resolves it against its
    // own cwd (which is the workspace).
    let probe_path_bash = probe_path.to_string_lossy().replace('\\', "/");
    let bash_cmd = format!("'{probe_path_bash}' '{target_name}'");

    let (rc, stdout, stderr) = run_sandbox_with_log(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "ah sandbox (M3.6 GetFinalPathNameByHandleW probe) exited \
         non-zero ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );

    // Parse OPENED= and RESOLVED= lines from the probe's stdout.
    let opened = stdout
        .lines()
        .find_map(|l| l.strip_prefix("OPENED="))
        .map(str::to_string)
        .unwrap_or_else(|| {
            panic!("probe did not emit an `OPENED=` line.\nstdout:\n{stdout}\nstderr:\n{stderr}")
        });
    let resolved = stdout
        .lines()
        .find_map(|l| l.strip_prefix("RESOLVED="))
        .map(str::to_string)
        .unwrap_or_else(|| {
            panic!("probe did not emit a `RESOLVED=` line.\nstdout:\n{stdout}\nstderr:\n{stderr}")
        });

    // Strip extended-length / NT-namespace prefixes for comparison.
    fn normalize(p: &str) -> String {
        let p = p.strip_prefix(r"\\?\").unwrap_or(p);
        let p = p.strip_prefix(r"\??\").unwrap_or(p);
        p.to_ascii_lowercase()
    }
    let opened_norm = normalize(&opened);
    let resolved_norm = normalize(&resolved);

    // The CRITICAL assertion: resolved path must NOT reveal the
    // daemon's backing-store directory.  AgentHarborFS lays the upper
    // layer out under a path that contains `AgentHarborFS` and / or
    // `branch\\upper`; if the rewrite hook isn't firing, RESOLVED
    // will contain one of these tell-tale components.
    let backing_store_markers = ["agentharborfs", "branch\\upper", "branch/upper"];
    for marker in &backing_store_markers {
        assert!(
            !resolved_norm.contains(marker),
            "M3.6 GetFinalPathNameByHandleW LEAK: the resolved path \
             returned by GetFinalPathNameByHandleW contained the \
             daemon's backing-store marker `{marker}`.  The rewrite \
             hook in handle_hooks.rs::GetFinalPathNameByHandleW is \
             not firing for this HANDLE, so a caller could round-trip \
             the path back through CreateFileW and bypass the shim \
             entirely.\nOPENED={opened}\nRESOLVED={resolved}\n\
             stderr:\n{stderr}",
        );
    }

    // Stronger assertion: the resolved path must refer to the same
    // workspace-side location as the opened path.  We tail-match on
    // the workspace-relative target name — the resolved path may
    // differ in volume-prefix form (\\?\ vs C:\) but the suffix
    // MUST end with our target file's name.
    assert!(
        resolved_norm.ends_with(&target_name.to_ascii_lowercase()),
        "M3.6 GetFinalPathNameByHandleW rewrite: resolved path does \
         not end with the workspace-side target name \
         `{target_name}`.\nOPENED={opened}\nRESOLVED={resolved}\n\
         stderr:\n{stderr}",
    );

    // Sanity: both paths should agree on the basename + the
    // workspace-side root segment.  We don't pin volume-prefix
    // form (the helper passes an absolute path that may or may not
    // have a `\\?\` prefix, and the rewrite stores whatever the
    // original CreateFileW caller passed).
    let opened_tail = opened_norm.rsplit('\\').next().unwrap_or(&opened_norm);
    let resolved_tail = resolved_norm.rsplit('\\').next().unwrap_or(&resolved_norm);
    assert_eq!(
        opened_tail, resolved_tail,
        "M3.6 GetFinalPathNameByHandleW: opened/resolved tail \
         components disagree.\nOPENED={opened}\nRESOLVED={resolved}",
    );

    // Belt-and-braces: confirm the hook fired in the log channel.
    assert!(
        stderr.contains("hook=GetFinalPathNameByHandleW"),
        "M3.6 GetFinalPathNameByHandleW: hook did not log even \
         though the helper invoked it.  Check that the hook is \
         wired into the shim's hook list and that \
         AGENTHARBORFS_INTERPOSE_LOG is honored.\nstderr:\n{stderr}",
    );
}

/// M3.8 (2026-05-27) — `GetFinalPathNameByHandleW` honors every
/// documented combination of volume-form (`VOLUME_NAME_DOS`,
/// `VOLUME_NAME_GUID`, `VOLUME_NAME_NT`, `VOLUME_NAME_NONE`) ×
/// name-form (`FILE_NAME_NORMALIZED`, `FILE_NAME_OPENED`).
///
/// Up through M3.6 the shim rewrite only handled
/// `VOLUME_NAME_DOS | FILE_NAME_NORMALIZED` — any other combination
/// either fell through (returning the daemon's backing-store path,
/// re-opening which would bypass the shim) or returned an error.
/// M3.8 closes the gap: every combination returns a WORKSPACE-SIDE
/// path in the requested form.
///
/// We launch the same `get_final_path_probe` helper but in `all` mode
/// — it walks all eight combinations and emits one
/// `RESOLVED_<form>=…` line per call.  The assertions:
///   * DOS form starts with `\\?\` and contains the workspace drive letter.
///   * GUID form starts with `\\?\Volume{` and ends in a workspace-relative path.
///   * NT form starts with `\Device\`.
///   * NONE form starts with `\` and is NOT prefixed with `\Device\` or `\\?\`.
///   * NONE of them contain the daemon's backing-store markers
///     (`AgentHarborFS`, `branch\upper`) — the original M3.6 rewrite property
///     extends to every flag variant.
///   * All forms tail-match on the workspace-relative target name.
///   * (Cross-form sanity) Normalized vs Opened forms either agree
///     (no `..` in the opened path) or differ in the expected way.
#[test]
#[serial_test::serial(env)]
fn e2e_windows_sandbox_interpose_get_final_path_honors_all_flag_variants() {
    let _env = env_snapshot::EnvSnapshot::take();
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let pid = std::process::id();

    let probe_path = PathBuf::from(env!("CARGO_BIN_EXE_get_final_path_probe"));
    assert!(
        probe_path.exists(),
        "probe binary missing: {}",
        probe_path.display()
    );

    let target_name = format!("gfp_all_{pid}.txt");
    std::fs::write(ws_path.join(&target_name), b"probe-content").expect("seed target");

    let probe_path_bash = probe_path.to_string_lossy().replace('\\', "/");
    let bash_cmd = format!("'{probe_path_bash}' '{target_name}' all");

    let (rc, stdout, stderr) = run_sandbox_with_log(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "ah sandbox (M3.8 all-flag-variants probe) exited non-zero ({rc}).\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
    );

    let resolved_line = |label: &str| -> String {
        let prefix = format!("RESOLVED_{label}=");
        stdout
            .lines()
            .find_map(|l| l.strip_prefix(&prefix))
            .map(str::to_string)
            .unwrap_or_else(|| {
                let err_prefix = format!("RESOLVED_{label}_ERR=");
                let err = stdout
                    .lines()
                    .find_map(|l| l.strip_prefix(&err_prefix))
                    .unwrap_or("<no _ERR line>");
                panic!(
                    "probe did not emit a `RESOLVED_{label}=` line (err line: {err}).\n\
                     stdout:\n{stdout}\nstderr:\n{stderr}",
                )
            })
    };

    let dos_normalized = resolved_line("DOS_NORMALIZED");
    let dos_opened = resolved_line("DOS_OPENED");
    let guid_normalized = resolved_line("GUID_NORMALIZED");
    let guid_opened = resolved_line("GUID_OPENED");
    let nt_normalized = resolved_line("NT_NORMALIZED");
    let nt_opened = resolved_line("NT_OPENED");
    let none_normalized = resolved_line("NONE_NORMALIZED");
    let none_opened = resolved_line("NONE_OPENED");

    let all_forms = [
        ("DOS_NORMALIZED", &dos_normalized),
        ("DOS_OPENED", &dos_opened),
        ("GUID_NORMALIZED", &guid_normalized),
        ("GUID_OPENED", &guid_opened),
        ("NT_NORMALIZED", &nt_normalized),
        ("NT_OPENED", &nt_opened),
        ("NONE_NORMALIZED", &none_normalized),
        ("NONE_OPENED", &none_opened),
    ];

    // Invariant 1 — no daemon backing-store leak in ANY form.
    let backing_store_markers = ["AgentHarborFS", "branch\\upper", "branch/upper"];
    for (label, value) in &all_forms {
        for marker in &backing_store_markers {
            assert!(
                !value.contains(marker),
                "M3.8 LEAK in form {label}: contains backing-store marker `{marker}`.\n\
                 value: {value}\nstderr:\n{stderr}",
            );
        }
    }

    // Invariant 2 — each form has the expected prefix shape.
    assert!(
        dos_normalized.starts_with(r"\\?\"),
        "DOS_NORMALIZED should start with \\\\?\\, got: {dos_normalized}",
    );
    assert!(
        dos_opened.starts_with(r"\\?\"),
        "DOS_OPENED should start with \\\\?\\, got: {dos_opened}",
    );
    assert!(
        guid_normalized.starts_with(r"\\?\Volume{"),
        "GUID_NORMALIZED should start with \\\\?\\Volume{{, got: {guid_normalized}",
    );
    assert!(
        guid_opened.starts_with(r"\\?\Volume{"),
        "GUID_OPENED should start with \\\\?\\Volume{{, got: {guid_opened}",
    );
    assert!(
        nt_normalized.starts_with(r"\Device\"),
        "NT_NORMALIZED should start with \\Device\\, got: {nt_normalized}",
    );
    assert!(
        nt_opened.starts_with(r"\Device\"),
        "NT_OPENED should start with \\Device\\, got: {nt_opened}",
    );
    assert!(
        none_normalized.starts_with('\\')
            && !none_normalized.starts_with(r"\Device\")
            && !none_normalized.starts_with(r"\\?\"),
        "NONE_NORMALIZED should start with a single backslash (no volume prefix), got: {none_normalized}",
    );
    assert!(
        none_opened.starts_with('\\')
            && !none_opened.starts_with(r"\Device\")
            && !none_opened.starts_with(r"\\?\"),
        "NONE_OPENED should start with a single backslash (no volume prefix), got: {none_opened}",
    );

    // Invariant 3 — every form's tail is the workspace-side target name.
    let lowered_target = target_name.to_ascii_lowercase();
    for (label, value) in &all_forms {
        assert!(
            value.to_ascii_lowercase().ends_with(&lowered_target),
            "form {label} does not end with workspace-side target `{target_name}`.\n\
             value: {value}\nstderr:\n{stderr}",
        );
    }

    // Belt-and-braces: confirm the hook fired in the log channel.
    assert!(
        stderr.contains("hook=GetFinalPathNameByHandleW"),
        "M3.8 GetFinalPathNameByHandleW: hook did not log even though the helper invoked it.\n\
         stderr:\n{stderr}",
    );
}

/// M3.7 deliverable — `NtQueryDirectoryFile` on a daemon-proxied
/// directory HANDLE applies the overlay's whiteout filtering.
///
/// Repro shape (the M3.6 gap this test closes):
///   1. Lower layer contains `A.txt`, `B.txt`, `C.txt`.
///   2. Inside the sandbox, `rm B.txt` records a whiteout on `B.txt`
///      in the daemon's overlay.
///   3. A helper binary invokes `NtCreateFile(FILE_DIRECTORY_FILE)`
///      on the workspace dir, then `NtQueryDirectoryFile` to
///      enumerate.
///   4. The enumeration MUST observe `A.txt` and `C.txt` only.
///      Before M3.7 the shim passed `NtQueryDirectoryFile` through
///      to the kernel on the daemon's backing-store directory
///      HANDLE — which sees raw upper-layer contents WITHOUT the
///      daemon's whiteout filter, so `B.txt` could resurrect (or
///      never appear if it was never upperized).  M3.7 routes the
///      call through `Request::DirRead { handle: fd_id }` which
///      applies upper/lower merge + whiteout filtering.
///
/// Skip pattern matches the existing `[skip] AgentHarborFS WinFsp mount
/// not available` shape.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_nt_query_directory_respects_whiteouts() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let pid = std::process::id();

    // Seed three files in the workspace; B will be deleted inside the
    // sandbox so the daemon records a whiteout on it.
    let suffix = pid;
    let names = [
        format!("A_{suffix}.txt"),
        format!("B_{suffix}.txt"),
        format!("C_{suffix}.txt"),
    ];
    for name in &names {
        std::fs::write(ws_path.join(name), b"seed").expect("seed file in workspace");
    }

    // Locate the helper binary.
    let probe_path = PathBuf::from(env!("CARGO_BIN_EXE_nt_query_dir_probe"));
    assert!(
        probe_path.exists(),
        "nt_query_dir_probe binary not found at {} — did Cargo build it? \
         See [[bin]] declaration in crates/ah-cli/Cargo.toml.",
        probe_path.display(),
    );

    // Build a bash recipe that (a) removes B (creating a daemon whiteout)
    // and (b) invokes the probe to enumerate the workspace directory.
    let probe_path_bash = probe_path.to_string_lossy().replace('\\', "/");
    let b_name = &names[1];
    let bash_cmd = format!(
        "set -e; \
         rm -f '{b_name}'; \
         '{probe_path_bash}' '.'"
    );

    let (rc, stdout, stderr) = run_sandbox_with_log(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "ah sandbox (M3.7 NtQueryDirectoryFile probe) exited non-zero ({rc}).\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
    );

    // Parse ENTRY=... lines.
    let entries: Vec<String> = stdout
        .lines()
        .filter_map(|l| l.strip_prefix("ENTRY=").map(str::to_string))
        .collect();
    assert!(
        stdout.contains("DONE"),
        "probe did not emit `DONE` line — it likely errored before completing enumeration. \
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // The CRITICAL assertion: B_{suffix}.txt MUST NOT appear.  If
    // M3.7 regresses, the kernel-pass-through path would see the
    // raw backing-store directory (which may or may not include
    // a stale B.txt depending on upper-layer materialization
    // state), so the deleted entry could resurrect.
    let a_name = &names[0];
    let c_name = &names[2];
    let saw_a = entries.iter().any(|e| e == a_name);
    let saw_b = entries.iter().any(|e| e == b_name);
    let saw_c = entries.iter().any(|e| e == c_name);

    assert!(
        saw_a,
        "M3.7 NtQueryDirectoryFile: expected A entry `{a_name}` was missing.\n\
         entries seen: {entries:?}\nstderr:\n{stderr}"
    );
    assert!(
        saw_c,
        "M3.7 NtQueryDirectoryFile: expected C entry `{c_name}` was missing.\n\
         entries seen: {entries:?}\nstderr:\n{stderr}"
    );
    assert!(
        !saw_b,
        "M3.7 NtQueryDirectoryFile WHITEOUT LEAK: `{b_name}` was deleted inside the sandbox \
         (which recorded a whiteout in the daemon's overlay), but it appeared in the \
         NtQueryDirectoryFile enumeration on a daemon-proxied directory HANDLE.  This \
         indicates the shim's NtQueryDirectoryFile hook is passing through to the kernel \
         on the backing-store directory HANDLE instead of routing through \
         Request::DirRead {{ handle: fd_id }} (which applies the daemon's upper/lower \
         overlay merge + whiteout filtering).  Check nt_hooks.rs::NtQueryDirectoryFile \
         and the HandleEntry::fd_id population in nt_fd_open_via_daemon.\n\
         entries seen: {entries:?}\nstderr:\n{stderr}"
    );

    // Belt-and-braces: confirm the hook fired in the log channel.
    assert!(
        stderr.contains("hook=NtQueryDirectoryFile"),
        "M3.7 NtQueryDirectoryFile: hook did not log even though the helper invoked it. \
         Check that the hook is wired into the shim's hook list and that \
         AGENTHARBORFS_INTERPOSE_LOG is honored.\nstderr:\n{stderr}"
    );
}

/// M3.9 (2026-05-27) — strict NT delete-on-close timing across a
/// `DuplicateHandle`d HANDLE.
///
/// Repro shape (the gap M3.9 closes):
///   1. Open the workspace file via `CreateFileW` → HANDLE A.
///   2. `DuplicateHandle(A)` → HANDLE B.
///   3. `SetFileInformationByHandle(A, FileDispositionInfo{DeleteFile=1})`.
///   4. Read 1 byte through B — must still succeed (file open).
///   5. `CloseHandle(A)` — refcount drops to 1, NOT zero; the daemon
///      MUST NOT have unlinked yet.
///   6. Read 1 byte through B AGAIN — must still succeed.
///   7. `CloseHandle(B)` — refcount drops to 0; the shim issues
///      `Request::Unlink` after the kernel releases the backing-store
///      HANDLE.
///   8. The probe stats the path inside the sandbox and must see
///      NotFound, while the host-side lower file remains intact after
///      the sandbox exits.
///
/// Pre-M3.9 the unlink was issued eagerly at step 3.  In that
/// scheme, the daemon's overlay would mark the file deleted BEFORE
/// step 4's read — which, depending on overlay semantics, could
/// either return stale-or-empty bytes or fail.  The deferred
/// scheme matches strict NT semantics where the deletion takes
/// effect at last-handle-close (step 7).
///
/// The probe (`deferred_delete_probe.exe`) emits one diagnostic
/// line per step; the test asserts each step's expected line
/// appears in stdout.
///
/// Skips with `[skip] AgentHarborFS WinFsp mount not available` when no
/// daemon mount is reachable.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_deferred_delete_on_close() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let pid = std::process::id();

    let probe_path = PathBuf::from(env!("CARGO_BIN_EXE_deferred_delete_probe"));
    assert!(
        probe_path.exists(),
        "deferred_delete_probe binary not found at {} — did Cargo build it? \
         See [[bin]] declaration in crates/ah-cli/Cargo.toml.",
        probe_path.display(),
    );

    // Seed the target file in the workspace.  The probe will mark
    // it delete-on-close, and after the sandbox exits we'll check
    // the host workspace dir to verify the file is gone.
    let target_name = format!("deferred_delete_{pid}.txt");
    std::fs::write(ws_path.join(&target_name), b"deferred-delete-content")
        .expect("seed deferred-delete target");

    let probe_path_bash = probe_path.to_string_lossy().replace('\\', "/");
    let bash_cmd = format!("'{probe_path_bash}' '{target_name}'");

    let (rc, stdout, stderr) = run_sandbox_with_log(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "M3.9 deferred-delete probe exited non-zero ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );

    // Verify every diagnostic line we expect.  Each line documents
    // a specific invariant — see deferred_delete_probe.rs for the
    // step-by-step semantics.
    let must_contain = [
        "OPENED=",
        "DUP_OK",
        "MARKED_DELETE_OK",
        "READ_B_BEFORE_CLOSE_A=",
        "CLOSED_A",
        "READ_B_AFTER_CLOSE_A=",
        "CLOSED_B",
        "STAT_AFTER_CLOSE_NOT_FOUND",
        "DONE",
    ];
    for needle in &must_contain {
        assert!(
            stdout.contains(needle),
            "M3.9 deferred-delete probe missing `{needle}` line — semantics broke.\n\
             stdout:\n{stdout}\nstderr:\n{stderr}",
        );
    }

    // Isolation invariant: the probe verified the file is gone inside the
    // sandbox after last-close, but the lower host workspace must still
    // retain its original file once the overlay branch is discarded.
    let host_after = ws_path.join(&target_name);
    assert!(
        host_after.exists(),
        "M3.9 deferred-delete probe: target file `{}` should remain on the host lower layer \
         after the sandboxed delete is represented as an overlay whiteout.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
        host_after.display(),
    );

    // Belt-and-braces: the shim's per-step structured-logging
    // should mention the deferred-delete dispatch.  Look for the
    // `FileDispositionInfo[mark-pending]` and
    // `FileDispositionInfo[deferred-unlink]` labels — those are
    // emitted ONLY by the M3.9 deferred-delete code path.
    assert!(
        stderr.contains("FileDispositionInfo[mark-pending]"),
        "M3.9 deferred-delete: shim did not log `FileDispositionInfo[mark-pending]`. \
         Either the SetFileInformationByHandle hook isn't routing through \
         the pending-delete flag, or AGENTHARBORFS_INTERPOSE_LOG is disabled.\nstderr:\n{stderr}",
    );
    assert!(
        stderr.contains("FileDispositionInfo[deferred-unlink]"),
        "M3.9 deferred-delete: shim did not log `FileDispositionInfo[deferred-unlink]`. \
         The close-site hook (CloseHandle / NtClose) is supposed to issue Request::Unlink \
         at last-HANDLE-close when pending_delete is set.\nstderr:\n{stderr}",
    );

    // Verify the kernel-side ReadFile through B succeeded BOTH times.
    // A zero-byte read here would indicate the file content was truncated
    // (which can happen if the eager-unlink semantics regressed).
    // We don't pin the exact byte count (the file has 23 bytes of seed
    // content), just that >=1 byte was read each time.
    let first_read_line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("READ_B_BEFORE_CLOSE_A="))
        .expect("READ_B_BEFORE_CLOSE_A line missing");
    let second_read_line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("READ_B_AFTER_CLOSE_A="))
        .expect("READ_B_AFTER_CLOSE_A line missing");
    let first_n: usize = first_read_line.trim().parse().unwrap_or(0);
    let second_n: usize = second_read_line.trim().parse().unwrap_or(0);
    assert_eq!(
        first_n, 1,
        "M3.9 deferred-delete: first read through B (before closing A) should have returned 1 byte; got {first_n}.\nstdout:\n{stdout}",
    );
    assert_eq!(
        second_n, 1,
        "M3.9 deferred-delete: second read through B (after closing A) should still return 1 byte (the file is not yet deleted); got {second_n}.\nstdout:\n{stdout}",
    );
}

/// M3.10 (2026-05-27): exercises cross-process `DuplicateHandle`
/// tracking end-to-end.  The parent probe opens a workspace file,
/// marks it delete-on-close, spawns a child process, duplicates the
/// HANDLE into the child, the child reads via the duplicated HANDLE
/// then closes it, the parent then closes its own HANDLE.  The shim's
/// M3.10 path is exercised at three points:
///
///   1. Parent's `NtDuplicateObject` hook (which `DuplicateHandle`
///      reaches) detects the cross-process target and sends `Request::AnnounceCrossProcessHandle` to the
///      daemon.
///   2. Child's `CloseHandle` (or `NtClose`) hook encounters an
///      unknown HANDLE and queries `Request::ResolveUnknownHandle`,
///      which HITs and populates the child's local HandleMap.
///   3. At the child's last close of the duplicated HANDLE, the shim
///      issues `Request::Unlink` because `pending_delete=true` and
///      `was_last=true`.
///
/// Skips with `[skip] AgentHarborFS WinFsp mount not available` when no
/// AgentHarborFS daemon mount is reachable.  Does NOT use `#[ignore]`.
///
/// Known limitation surfaced by this test on the CI runner: Detours'
/// child-process auto-injection MAY or may not propagate to the
/// `cross_proc_dup_probe child` invocation spawned by the parent
/// probe.  If it doesn't, the child won't have the shim loaded and
/// the `Request::ResolveUnknownHandle` will never fire — the test
/// detects this via the missing `CrossProcessHandle[resolved]` log
/// line and fails with a diagnostic message recommending the
/// follow-up (hooking `CreateProcessW` in the shim to force
/// `DetourCreateProcessWithDllsW` for child spawns).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_cross_process_duplicate_handle_defers_unlink() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(
            "e2e_windows_sandbox_interpose_cross_process_duplicate_handle_defers_unlink",
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let pid = std::process::id();

    let probe_path = PathBuf::from(env!("CARGO_BIN_EXE_cross_proc_dup_probe"));
    assert!(
        probe_path.exists(),
        "cross_proc_dup_probe binary not found at {} — did Cargo build it? \
         See [[bin]] declaration in crates/ah-cli/Cargo.toml.",
        probe_path.display(),
    );

    // Seed the target file in the workspace.
    let target_name = format!("cross_proc_dup_{pid}.txt");
    std::fs::write(
        ws_path.join(&target_name),
        b"cross-process-duplicate-handle-content",
    )
    .expect("seed cross-proc-dup target");

    let probe_path_bash = probe_path.to_string_lossy().replace('\\', "/");
    let bash_cmd = format!("'{probe_path_bash}' parent '{target_name}'");

    let (rc, stdout, stderr) = run_sandbox_with_log(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );

    assert_eq!(
        rc, 0,
        "M3.10 cross-process-dup probe exited non-zero ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );

    // Verify the parent's diagnostic lines.
    let parent_must_contain = [
        "OPENED=",
        "MARKED_DELETE_OK",
        "CHILD_SPAWNED",
        "DUP_TO_CHILD_OK",
        "CLOSED_PARENT",
        "DONE",
    ];
    for needle in &parent_must_contain {
        assert!(
            stdout.contains(needle),
            "M3.10 cross-process-dup: parent missing `{needle}` line.\n\
             stdout:\n{stdout}\nstderr:\n{stderr}",
        );
    }

    // Verify the child's diagnostic lines.  These prove the child
    // was successfully launched with the shim injected — if the
    // child were unshimmed, the `READ_OK=` and `CHILD_CLOSED` lines
    // would still print (no shim required to call ReadFile +
    // CloseHandle) but the daemon-side log signals below would be
    // absent.
    let child_must_contain = ["CHILD_STARTED", "READ_OK=", "CHILD_CLOSED", "CHILD_DONE"];
    for needle in &child_must_contain {
        assert!(
            stdout.contains(needle),
            "M3.10 cross-process-dup: child missing `{needle}` line — the parent's \
             CreateProcessW didn't spawn the child correctly or the child crashed.\n\
             stdout:\n{stdout}\nstderr:\n{stderr}",
        );
    }

    // Shim log signals.  These prove the M3.10 code path fired
    // end-to-end:
    //
    //   - `hook=NtDuplicateObject` + `DuplicateHandle[cross-process-announce]`
    //     proves the parent's duplication hook saw the cross-
    //     process target and announced to the daemon.
    //   - `CrossProcessHandle[resolved]` or `PassedHandle[adopted]`
    //     proves the child's shim took the HANDLE's metadata from the
    //     daemon: on demand at its close, or — since the child is
    //     suspended until the announce is recorded — from the
    //     announcements it reads when it connects
    //     (`agentharborfs-interpose-shim` `windows/passed_handles.rs`).
    //   - `FileDispositionInfo[deferred-unlink]` proves the child's
    //     close-site issued Request::Unlink at last-close.
    //
    // If `CrossProcessHandle[resolved]` is missing, the most likely
    // cause is that the child process did NOT have the shim
    // injected (Detours' auto-propagation to child processes did
    // not fire).  In that case the test fails here with a
    // diagnostic, and the follow-up is to hook CreateProcessW in
    // the shim so the parent's spawn-of-child always goes through
    // DetourCreateProcessWithDllsW.
    assert!(
        stderr.contains("DuplicateHandle[cross-process-announce]"),
        "M3.10: the parent's NtDuplicateObject hook did NOT log the cross-process announce. \
         Either the hook isn't firing (Detours injection failed in the parent), or the \
         M3.10 announce code path is broken.  AGENTHARBORFS_INTERPOSE_LOG=1 is set.\n\
         stderr:\n{stderr}",
    );
    assert!(
        stderr.contains("CrossProcessHandle[resolved]") || stderr.contains("PassedHandle[adopted]"),
        "M3.10: the child's CloseHandle did NOT resolve the cross-process HANDLE via \
         the daemon.  Most likely cause: the child process was launched without the \
         shim injected (Detours did NOT auto-propagate to the child).  The fix is to \
         hook CreateProcessW in the shim so child processes are spawned via \
         DetourCreateProcessWithDllsW.\nstderr:\n{stderr}",
    );
    assert!(
        stderr.contains("FileDispositionInfo[deferred-unlink]"),
        "M3.10: the deferred Request::Unlink did not fire at last-close.  This means \
         the cross-process HANDLE was either never resolved (so the child's HandleMap \
         entry was never created), or the pending_delete flag was lost between \
         parent and child.\nstderr:\n{stderr}",
    );

    // Isolation invariant: the deferred Request::Unlink runs in the
    // sandbox (the overlay branch only).  The lower host workspace
    // MUST retain its original file — exactly the same invariant as
    // the M3.9 deferred-delete test asserts at line 2255.  Matching
    // that invariant pins both code paths (M3.9 same-process and
    // M3.10 cross-process) to the same overlay-whiteout semantics
    // rather than letting M3.10 silently regress into eager host-fs
    // deletion.
    let host_after = ws_path.join(&target_name);
    assert!(
        host_after.exists(),
        "M3.10 cross-process-dup: target file `{}` should remain on the host lower \
         layer after the sandboxed deferred-unlink — the overlay branch records the \
         deletion as a whiteout but never touches the lower file.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
        host_after.display(),
    );
}

/// Spec §5.10 (`Local-Sandboxing-on-Windows.md`, "Read-only passthrough is
/// respelled past the device map"): the shim must hand an out-of-workspace
/// path on the *redirected* drive to the real syscall under the drive's
/// pre-redirect volume-GUID name, so the kernel resolves it straight to NTFS
/// instead of walking it into the session's WinFsp branch.
///
/// Why this test exists: §5.8's safety net redirects a whole DRIVE LETTER,
/// so it also catches every read-only-passthrough path that happens to live
/// on the workspace's drive — a toolchain directory, for instance. Each of
/// those reads then becomes a user-mode filesystem round-trip. On the
/// `csources_v3` build in
/// `e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises`
/// below, that is the difference between a 620 s and a 190-230 s build phase
/// (three measurements in §5.10).
///
/// The test is deliberately **two-directional**, which is what makes it
/// non-tautological: the same probe runs once with the respelling enabled and
/// once with `AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL=0`, and asserts the
/// mechanism fires in the first and not the second. Both runs must still READ
/// the file successfully — M4's "`ReadOnlyPassthrough` READS still succeed"
/// requirement (`Windows-Sandbox-Path-Class-Enforcement.milestones.org` M4)
/// is the property the respelling must not disturb, and a respelled open that
/// the kernel refused would show up here as a failed `cat`.
///
/// The probe reads the file twice, through two different runtimes, because
/// only one of them exercises the respelling:
///
/// * `cat` is MSYS/Cygwin coreutils. Cygwin's `open()` must be able to return
///   a directory handle, so it does NOT set `FILE_NON_DIRECTORY_FILE`, and the
///   containment guard in `nt_hooks::open_cannot_yield_directory_handle`
///   therefore (correctly) declines to respell it. Measured: every `cat` open
///   in this probe logs `req=passthrough`, never `req=passthrough-respelled`.
/// * `git.exe` is a native MinGW binary with no MSYS runtime dependency, so its
///   reads go through msvcrt → `CreateFileW`, which sets
///   `FILE_NON_DIRECTORY_FILE` unless `FILE_FLAG_BACKUP_SEMANTICS` was asked
///   for. That is the shape the respelling covers, and it is also the shape
///   the workload that motivated §5.10 is made of (a toolchain of native
///   compilers, assemblers and linkers).
///
/// `git hash-object` doubles as a content check that is independent of the
/// spelling: the blob hash must be identical in both runs, so a respelled open
/// that returned even one different byte fails here.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_read_only_passthrough_is_respelled_past_the_device_map() {
    const TEST_NAME: &str =
        "e2e_windows_sandbox_interpose_read_only_passthrough_is_respelled_past_the_device_map";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(
            TEST_NAME,
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // The subject has to sit OUTSIDE the workspace but on the SAME drive, so
    // that it is `ReadOnlyPassthrough` (§5.2 row 3) *and* covered by the
    // whole-drive device-map redirect. The workspace's own parent directory is
    // both by construction.
    let outside_dir = ws_path
        .parent()
        .expect("the test workspace is a tempdir, so it always has a parent")
        .to_path_buf();
    assert_eq!(
        drive_letter_of(&outside_dir),
        drive_letter_of(ws_path),
        "the probe subject must be on the drive the sandbox redirects, otherwise \
         it is not the traffic §5.10 is about"
    );
    const MARKER: &str = "respell-probe-payload-6f1c2a";
    let outside_file = outside_dir.join(format!("ah-respell-probe-{}.txt", std::process::id()));
    std::fs::write(&outside_file, format!("{MARKER}\n")).unwrap_or_else(|err| {
        panic!(
            "failed to seed the out-of-workspace probe file {}: {err}",
            outside_file.display()
        )
    });
    // Forward slashes: MSYS bash accepts `D:/…` verbatim and does not mangle
    // it the way it would a backslash spelling inside a double-quoted string.
    let probe_path = outside_file.to_string_lossy().replace('\\', "/");
    let bash_cmd = format!(
        "set -e; \
         test -f '{probe_path}'; \
         cat '{probe_path}'; \
         echo \"HASH=$(git hash-object '{probe_path}')\"; \
         echo PROBE_OK"
    );

    /// One launch plus the respelled-hook count from its per-process shim
    /// logs.  Returns `(rc, stdout, stderr, respelled_line_count, log_dir)`.
    fn probe(
        ah: &std::path::Path,
        ws_path: &std::path::Path,
        bash_cmd: &str,
        control_path: &std::path::Path,
        label: &str,
        respell: &str,
    ) -> (i32, String, String, usize, PathBuf) {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let log_dir = shim_log_root(ws_path).join(format!(
            "ah-shim-log-respell-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&log_dir).unwrap_or_else(|err| {
            panic!(
                "failed to create shim log directory {}: {err}",
                log_dir.display()
            )
        });
        let (rc, stdout, stderr) = run_sandbox_with_env(
            ah,
            ws_path,
            "agentharborfs-interpose",
            bash_cmd,
            control_path,
            &[
                ("AGENTHARBORFS_INTERPOSE_LOG_DIR", log_dir.as_os_str()),
                ("AGENTHARBORFS_INTERPOSE_LOG", std::ffi::OsStr::new("1")),
                (
                    "AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL",
                    std::ffi::OsStr::new(respell),
                ),
            ],
            SandboxNetwork::Isolated,
        );
        // Count `req=passthrough-respelled` across every process's log.
        let mut respelled = 0usize;
        if let Ok(entries) = std::fs::read_dir(&log_dir) {
            for entry in entries.flatten() {
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    respelled += text.matches("req=passthrough-respelled").count();
                }
            }
        }
        (rc, stdout, stderr, respelled, log_dir)
    }

    let (rc_on, stdout_on, stderr_on, respelled_on, log_dir_on) =
        probe(&ah, ws_path, &bash_cmd, &control_path, "on", "1");
    let (rc_off, stdout_off, stderr_off, respelled_off, log_dir_off) =
        probe(&ah, ws_path, &bash_cmd, &control_path, "off", "0");
    let _ = std::fs::remove_file(&outside_file);

    // ── Direction 1: the mechanism is ON and it fires ──────────────────
    assert_eq!(
        rc_on, 0,
        "the probe must succeed with the respelling enabled — a respelled path \
         the kernel cannot resolve would fail the read here, which is exactly \
         the regression this assertion is for.\nstdout:\n{stdout_on}\nstderr:\n{stderr_on}"
    );
    assert!(
        stdout_on.contains(MARKER) && stdout_on.contains("PROBE_OK"),
        "M4 requires `ReadOnlyPassthrough` READS to keep succeeding; the \
         respelled open must return the same bytes as the un-respelled one.\n\
         stdout:\n{stdout_on}\nstderr:\n{stderr_on}"
    );
    assert!(
        respelled_on > 0,
        "no hook logged `req=passthrough-respelled` for an out-of-workspace path \
         on the redirected drive, so §5.10's mechanism did not engage and every \
         such read is still being served through the session's WinFsp branch. \
         Shim logs: {}",
        log_dir_on.display()
    );

    // ── Direction 2: with the mechanism OFF it does not fire ───────────
    // This is the ablation, run in the same test so the two directions cannot
    // drift apart: if the assertion above could pass without the respelling
    // code, this one would fail.
    assert_eq!(
        rc_off, 0,
        "the probe must also succeed with the respelling disabled — the \
         un-respelled path is the pre-existing behaviour.\n\
         stdout:\n{stdout_off}\nstderr:\n{stderr_off}"
    );
    assert!(
        stdout_off.contains(MARKER) && stdout_off.contains("PROBE_OK"),
        "stdout:\n{stdout_off}\nstderr:\n{stderr_off}"
    );
    assert_eq!(
        respelled_off,
        0,
        "`AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL=0` must switch the \
         mechanism off completely — it is the operator's opt-out and the \
         ablation lever for the §5.10 measurements. Shim logs: {}",
        log_dir_off.display()
    );

    // ── The two spellings must return identical bytes ──────────────────
    // A spelling-independent content check: `git hash-object` prints the blob
    // hash of what it actually read, so a respelled open that resolved to a
    // different file — or returned even one different byte — diverges here.
    let hash_of = |out: &str, label: &str| -> String {
        out.lines()
            .find_map(|l| l.strip_prefix("HASH="))
            .map(|h| h.trim().to_string())
            .unwrap_or_else(|| panic!("the {label} probe printed no HASH= line:\n{out}"))
    };
    let hash_on = hash_of(&stdout_on, "respell-on");
    let hash_off = hash_of(&stdout_off, "respell-off");
    assert_eq!(
        hash_on, hash_off,
        "the respelled read must return byte-identical content to the \
         un-respelled read; `\\??\\Volume{{…}}\\<rest>` and `\\??\\D:\\<rest>` \
         name the same file and must never diverge"
    );
    assert_eq!(
        hash_on.len(),
        40,
        "expected a git blob SHA-1, got {hash_on:?}"
    );

    let _ = std::fs::remove_dir_all(&log_dir_on);
    let _ = std::fs::remove_dir_all(&log_dir_off);
}

/// Fix-4 (2026-05-31): pins the exact symptom that `just bench-nim`'s
/// `sandbox-agentharborfs-interpose` cell hits at the csources-build phase.
///
/// The bench's Nim csources `build.sh` runs from `csources_v3/` and
/// finishes with:
///
///     gcc -o ../bin/nim c_code/.../*.o
///     : SUCCESS
///     FATAL: stage0 nim binary missing after csources build: bin/nim
///
/// i.e. gcc's link step prints SUCCESS (exit 0) but the subsequent
/// `[ -x bin/nim ]` probe finds no file.  The output path `../bin/nim`
/// is workspace-rooted (cwd=`<ws>/csources_v3/`, so `../bin/nim` ==
/// `<ws>/bin/nim`), and the lower-layer `<ws>/bin/` already contains
/// a few pre-seeded files (`empty.txt`, `nim-gdb`, `nim-gdb.bat` in
/// the real bench-repos cache).  This combination — a write to a
/// parent-relative path in a pre-populated overlay dir — is the
/// minimum repro of the materialisation bug.
///
/// The probe mirrors the bench shape verbatim — a real `csources_v3`
/// fetch and the real `build.sh` — so a regression here is the bench's
/// regression, captured in about a minute instead of ~10 minutes per
/// matrix cell.
///
/// # The compiler is pinned, exactly as the bench pins it
///
/// `build.sh` compiles with `$CC`, and `CC=gcc` means "the first `gcc` on
/// PATH".  On this project's Windows hosts that can be FPC's
/// `…\fpc\3.2.2\bin\i386-Win32\gcc.exe`: a 32-bit gcc **2.95** driver with
/// no `cc1`, which cannot compile anything even outside the sandbox
/// (`gcc.exe: installation problem, cannot exec 'cc1'`).  Inside it, it also
/// cannot be injected with the 64-bit shim, so it runs outside both the
/// hooks and the § 5.8 device map, sees the host workspace instead of the
/// overlay, and fails the first compile with
/// `gcc.exe: c_code/1_2/@psystem@sexceptions.nim.c: No such file or
/// directory` — `set -e` then ends the script right after the fetch and
/// checkout.  That was this test's failure from 2026-09-23 on, with every
/// shim build (research log, 2026-09-24): an environment defect, not the
/// materialisation bug it exists to catch.  So the script puts the DIY
/// MinGW `gcc` first on PATH, as `bench-nim-bootstrap.sh` does, and refuses
/// to run with any other (`WRONG_GCC`, exit 97) rather than report a
/// compiler problem as a file-system one.
#[test]
#[serial_test::serial(env)]
fn e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises() {
    let _env = env_snapshot::EnvSnapshot::take();
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(
            "e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises",
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    // See the doc comment: the bench's toolchain, not whatever `gcc` wins
    // the PATH race.
    let Some(gcc) = mingw_gcc() else {
        skip(
            "e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises",
            "no MinGW gcc under $AGENT_HARBOR_WINDOWS_DIY_INSTALL_ROOT\\mingw-gcc (default \
             D:\\blocksense-dev-deps) — csources_v3's build.sh needs the toolchain the \
             bench builds with.",
        );
        return;
    };
    let gcc_bin = gcc.parent().expect("gcc.exe has a parent directory").to_path_buf();

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Set up fork-probe dir BEFORE the sandbox runs so the shim's
    // init() writes a per-PID marker file for every process the
    // shim DLL is loaded into.  Used to determine empirically
    // whether init() runs in Cygwin/MSYS2 fork-child subshells —
    // see comment in crates/agentharborfs-interpose-shim/src/windows/mod.rs
    // init().  Inherits to ah-cli child via env, ah-cli to sandbox
    // bash via env_vars push, bash to subshells via the standard
    // env inheritance.
    let fork_probe_dir =
        std::env::temp_dir().join(format!("agentharborfs_fork_probe_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fork_probe_dir);
    std::fs::create_dir_all(&fork_probe_dir).expect("mkdir fork-probe-dir");
    // SAFETY: tests are single-threaded under nextest --profile single;
    // we only call set_var on env vars not used by other tests.
    unsafe {
        std::env::set_var(
            "AGENTHARBORFS_INTERPOSE_FORK_PROBE_DIR",
            fork_probe_dir.as_os_str(),
        );
        std::env::set_var("STACKABLE_HOOKS_FORK_PROBE_DIR", fork_probe_dir.as_os_str());
    }

    // Seed `bin/` with the same shape as the Nim csources cache:
    // pre-existing tracked files in the lower layer plus a `src/`
    // subdirectory the sandboxed write originates from.  The
    // pre-existing entries are what makes the overlay branch
    // partially-populated for `bin/` BEFORE the sandboxed write runs,
    // which is the precondition that exposes the materialisation bug.
    let bin_dir = ws_path.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("mkdir bin");
    std::fs::write(bin_dir.join("empty.txt"), b"placeholder\n").expect("seed empty.txt");
    std::fs::write(bin_dir.join("nim-gdb"), b"#!/bin/sh\necho stub\n").expect("seed nim-gdb");
    std::fs::write(bin_dir.join("nim-gdb.bat"), b"@echo off\necho stub\n")
        .expect("seed nim-gdb.bat");

    // csources_v3/build.sh probes `[ -s ../koch.nim ]` to decide
    // whether it's running INSIDE a Nim source tree.  When the probe
    // is true it writes the stage0 binary to `../bin/nim` (workspace-
    // rooted) instead of `bin/nim` (cwd-relative).  The bench-nim
    // matrix is always run from a Nim worktree so the probe is true
    // every time and the link target is `../bin/nim` — this is the
    // exact code path the bug lives on.  Seed a non-empty koch.nim
    // sentinel so our reproducer takes the same path.
    std::fs::write(ws_path.join("koch.nim"), b"# koch sentinel\n").expect("seed koch.nim sentinel");

    let out_name = "nim";

    // Mirror the bench exactly: actually clone csources_v3 and run
    // its real build.sh inside the sandbox.  The bench's failing
    // cell does `(cd csources_v3 && CC=gcc sh build.sh)` from
    // cwd=workspace root, then probes `bin/nim` from the workspace
    // root AFTER the subshell exits.  We replicate that exact shape
    // so the failure mode reproduces in <2 min instead of the bench's
    // ~3 min per cell.
    // Pin to the same csources_v3 commit the bench uses so the build.sh
    // we exercise is byte-for-byte the one whose `gcc -o ../bin/nim`
    // link step is the canonical failure-trigger.  Master moved past
    // this commit and the newer build.sh writes to `bin/nim` (cwd-
    // relative), which masks the bug.
    let csources_hash = "eeab3ac46e93f10efda8e58c4db02b9438319d71";
    // Minimal probe BEFORE the heavy clone+build: from inside
    // csources_v3/, can we see workspace/koch.nim via the
    // parent-relative path `../koch.nim`?  build.sh's `[ -s
    // ../koch.nim ]` triggers off this exact check; if it fails
    // inside interpose the bug is bigger than the link step.
    let bash_cmd = format!(
        "set -e; \
         gcc_dir=\"$(cygpath -u {gcc_bin})\"; \
         export PATH=\"$gcc_dir:$PATH\"; \
         case \"$(command -v gcc)\" in \"$gcc_dir\"/*) ;; \
           *) echo \"WRONG_GCC $(command -v gcc)\" >&2; exit 97;; esac; \
         echo \"workspace contents:\"; ls -la; \
         mkdir -p csources_v3; \
         ( \
           cd csources_v3 && \
           echo \"FROM csources_v3, ls .. :\" && ls -la .. && \
           echo \"FROM csources_v3, [ -s ../koch.nim ]:\" && \
           if [ -s ../koch.nim ]; then echo '  -s YES'; else echo '  -s NO'; fi && \
           echo \"FROM csources_v3, [ -e ../koch.nim ]:\" && \
           if [ -e ../koch.nim ]; then echo '  -e YES'; else echo '  -e NO'; fi && \
           echo \"FROM csources_v3, stat ../koch.nim:\" && \
           stat ../koch.nim 2>&1 || true; \
         ); \
         mkdir -p csources_v3; \
         ( \
           cd csources_v3 && \
           git init -q && \
           git remote add origin https://github.com/nim-lang/csources_v3.git && \
           git fetch -q --depth 1 origin {hash} && \
           git checkout -q {hash}; \
         ); \
         ( \
           cd csources_v3 && CC=gcc bash build.sh; \
         ); \
         echo \"build.sh-completed\"; \
         ls -la bin/; \
         if [ ! -x \"bin/{name}\" ] && [ ! -x \"bin/{name}.exe\" ]; then \
           echo 'PROBE_FAIL: bin/{name} missing after build.sh' >&2; \
           ls -la bin/ >&2; \
           exit 4; \
         fi; \
         echo 'PROBE_OK: bin/{name} materialised'",
        name = out_name,
        hash = csources_hash,
        // Native spelling on purpose; see the escape-census test for why a
        // `D:/...` PATH entry would be split at its colon by MSYS2.
        gcc_bin = bash_single_quote(&gcc_bin.to_string_lossy()),
    );

    // `--allow-network true`: the probe's subject is the `gcc -o ../bin/nim`
    // link step of the REAL csources_v3 `build.sh` at a pinned commit, which
    // this test must first clone from GitHub. Under the production default the
    // session has no network (spec §6/§7.1, enforced since `10ab87cb4`) and the
    // clone dies with `Failed to connect to github.com:443`, exit 128, before
    // any file is written. Relaxing network policy leaves the filesystem
    // assertion — that `../bin/nim` materialises in the overlay — untouched.
    let (rc, stdout, stderr) = run_sandbox_with_network(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
        SandboxNetwork::Allowed,
    );

    // Dump fork-probe results for diagnostic visibility regardless
    // of test outcome.  Each file represents a process the shim DLL
    // was loaded into AND ran init() on.  Compare against the
    // dll-loaded eprintln set in stderr — if init() ran but eprintln
    // didn't surface, we know the proxychains state-restore protocol
    // is the right fix path (DllMain runs in fork children, only
    // data state is stale).  If init() did NOT run for fork children
    // visible in the process tree, the injection itself is bypassed.
    {
        let entries: Vec<_> = std::fs::read_dir(&fork_probe_dir)
            .map(|d| d.filter_map(|e| e.ok()).collect())
            .unwrap_or_default();
        diag(&format!(
            "\n=== fork-probe: shim init() fired in {} processes (dir={}) ===",
            entries.len(),
            fork_probe_dir.display()
        ));
        for entry in &entries {
            if let Ok(content) = std::fs::read_to_string(entry.path()) {
                diag(&format!("  - {}", content.trim()));
            }
        }
        diag("=== end fork-probe ===\n");
    }

    assert_eq!(
        rc, 0,
        "Fix-4: workspace-rooted write via `../bin/<name>` from a \
         subdirectory should materialise the file in the overlay, but \
         the post-write `[ -e bin/<name> ]` probe failed.  This is the \
         exact bug that makes `just bench-nim`'s \
         sandbox-agentharborfs-interpose cell exit 4 at the csources-build \
         FATAL probe — gcc's link reports SUCCESS but the linked \
         binary is invisible to the next bash statement in the same \
         sandbox invocation.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        stdout.contains("PROBE_OK"),
        "Expected PROBE_OK marker on stdout but got:\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

/// FETCH_HEAD write-then-read visibility inside the AgentHarborFS interpose
/// overlay.  This is the minimal repro of the bench-nim
/// `ah_preseed_koch_tools_dependencies` failure at
/// `bench/scripts/builtin/bench-nim-bootstrap.sh` line 124-127: the
/// HEAD branch of `ah_git_init_fetch_checkout` runs
///
///   git fetch -q --depth 1 origin HEAD
///   git checkout -q FETCH_HEAD
///
/// in the SAME subshell.  `git fetch` writes `.git/FETCH_HEAD`; the
/// immediately-following `git checkout` opens `.git/FETCH_HEAD` — and
/// on the current (2026-07-21) interpose overlay build fails with
///
///   pathspec 'FETCH_HEAD' did not match any file(s) known to git
///
/// even though the file physically exists on disk (verifiable via
/// `ls .git/FETCH_HEAD` from OUTSIDE the same-subshell sequence).
///
/// The equivalent pinned-commit branch of the same helper (line 138,
/// `git checkout -q "$commit"`) works — it doesn't have to read
/// `.git/FETCH_HEAD`, only the objects newly landed by `git fetch`
/// (which do commit correctly).  So the regression is specifically
/// the write-then-read visibility of `FETCH_HEAD` across a
/// path-resolution branch boundary — the exact area touched by
/// `dc78089e7 fix(agentharborfs-core): don't hold branches across
/// path-resolution traversal` and siblings in the 2026-07-06 →
/// 2026-07-21 window.
///
/// The probe emits three markers so a failing run identifies the
/// visibility hole precisely:
///   FETCH_HEAD_FILE_STAT=<stat exit code>
///   FETCH_HEAD_REV_PARSE=<rev-parse exit code>
///   FETCH_HEAD_CHECKOUT=<checkout exit code>
/// - all three 0 → the interpose overlay is healthy.
/// - stat=0 rev-parse=0 checkout!=0 → the checkout's open of
///   `.git/FETCH_HEAD` sees a stale/missing view.
/// - stat!=0 → the fetch's write never landed on the overlay branch.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_git_fetch_head_visibility() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(
            "e2e_windows_sandbox_interpose_git_fetch_head_visibility",
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Use the exact URL bench-nim-bootstrap.sh uses for the HEAD-
    // fetch path (dist/c2nim) so any repo-specific fetch behaviour
    // matches the bench's shape byte-for-byte.
    let url = "https://github.com/nim-lang/c2nim.git";

    // The probe deliberately mirrors ah_git_init_fetch_checkout's
    // HEAD branch verbatim, with instrumentation between fetch and
    // checkout so we can distinguish (a) write-never-landed vs
    // (b) checkout-can't-see-it-but-file-exists.
    let bash_cmd = format!(
        "set -e; \
         mkdir -p repro; \
         ( \
           cd repro && \
           git init -q && \
           git remote add origin {url} && \
           echo 'FETCHING'; \
           git fetch -q --depth 1 origin HEAD; \
           echo 'FETCH_DONE'; \
           if [ -e .git/FETCH_HEAD ]; then \
             echo 'FETCH_HEAD_FILE_STAT=0'; \
           else \
             echo 'FETCH_HEAD_FILE_STAT=1 (file missing on overlay)'; \
           fi; \
           echo 'ls .git:'; ls -la .git/ || true; \
           if git rev-parse FETCH_HEAD >/dev/null 2>&1; then \
             echo 'FETCH_HEAD_REV_PARSE=0'; \
           else \
             echo 'FETCH_HEAD_REV_PARSE=1 (git cannot resolve FETCH_HEAD ref)'; \
           fi; \
           if git checkout -q FETCH_HEAD 2>&1; then \
             echo 'FETCH_HEAD_CHECKOUT=0'; \
           else \
             checkout_rc=$?; \
             echo \"FETCH_HEAD_CHECKOUT=$checkout_rc (git checkout FETCH_HEAD failed)\"; \
             exit $checkout_rc; \
           fi; \
         ); \
         echo 'PROBE_OK: fetch-then-checkout completed'",
        url = url,
    );

    // `--allow-network true`: the probe's subject is `.git/FETCH_HEAD`
    // write-then-read visibility, and the write only happens because a real
    // `git fetch` against the upstream above produces it. Under the production
    // default the session has no network (spec §6/§7.1, enforced since
    // `10ab87cb4`) and the fetch dies with `Failed to connect to
    // github.com:443`, so all three markers below would report a network
    // failure dressed up as an overlay-visibility failure. Nothing about the
    // filesystem assertion changes.
    let (rc, stdout, stderr) = run_sandbox_with_network(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
        SandboxNetwork::Allowed,
    );

    // Always dump the captured output so a failing run makes clear
    // which of the three markers fired.
    diag(&format!(
        "\n=== e2e_windows_sandbox_interpose_git_fetch_head_visibility ===\n\
         rc={rc}\n\
         --- stdout ---\n{stdout}\n\
         --- stderr ---\n{stderr}\n\
         === end ===\n"
    ));

    assert_eq!(
        rc, 0,
        "git fetch → git checkout FETCH_HEAD in the same subshell must \
         succeed inside `ah sandbox --fs-snapshots \
         agentharborfs-interpose`. This is the exact shape of \
         ah_git_init_fetch_checkout's HEAD branch at \
         bench/scripts/builtin/bench-nim-bootstrap.sh line 124-127. \
         When it fails the bench-nim sandbox-agentharborfs-interpose cells \
         exit 1 during ah_preseed_koch_tools_dependencies with \
         `pathspec 'FETCH_HEAD' did not match any file(s) known to git`.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        stdout.contains("PROBE_OK"),
        "Expected PROBE_OK marker on stdout but got:\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

// ── WinFsp transport: drive-shaped branch layout end-to-end ─────────
//
// The tests above all drive `--fs-snapshots agentharborfs-interpose` (or the
// `agentharborfs` auto-select spelling).  The block below pins the OTHER
// public spellings of the Windows WinFsp transport — `agentharborfs-fuse`
// and its documented `agentharborfs-winfsp` alias — which the
// `sandbox-agentharborfs-winfsp*` bench-nim cells actually use.

/// Sentinel content for the nested repo's `README.md`.  Asserting the
/// sandbox reads exactly these bytes pins the WinFsp host's overlay
/// lower-root (commit 44f984518) at the CLI level.
const WINFSP_LOWER_LAYER_CONTENT: &str = "WINFSP_LOWER_LAYER_READTHROUGH_OK";

/// Build a workspace fixture shaped like the bench-nim checkout: a
/// single-VCS repository nested inside a directory that itself holds
/// several sibling VCS roots.
///
/// This is the shape that makes `agentharborfs_core::workspace::
/// detect_workspace_root` climb to the multi-repo *parent* — the trap
/// that commit 44f984518 fixed by pinning the lazy WinFsp host's
/// `--workspace-root` to the sandbox's explicit repo.  Reproducing the
/// shape here means the read-through assertion below (`cat README.md`
/// resolving to the workspace's own file) also exercises that pin
/// end-to-end: if the host's overlay `lower_root` ever regresses back
/// to the multi-repo parent, the workspace file stops reading through
/// and this test fails alongside `resolve_host_workspace_root`'s unit
/// regression.
///
/// Returns `(tempdir_guard, nested_repo_path)`.
fn nested_multi_repo_workspace() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dev = tmp.path().join("dev");
    // Two sibling VCS roots directly under `dev` → `dev` looks like a
    // multi-repo workspace to the detector.
    for sibling in ["sibling-a", "sibling-b"] {
        std::fs::create_dir_all(dev.join(sibling).join(".git")).expect("sibling repo");
    }
    // The sandboxed repo is a *nested* single repo, mirroring
    // `…\.repo\projects\resources\bench-repos\nim-bootstrap`.
    let nested = dev.join(".repo").join("projects").join("bench-repos").join("nested-repo");
    std::fs::create_dir_all(&nested).expect("nested repo dir");

    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&nested)
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed in nested repo");
    for (key, value) in [
        ("user.email", "ah-test@example.invalid"),
        ("user.name", "ah-test"),
    ] {
        let _ = Command::new("git").args(["config", key, value]).current_dir(&nested).status();
    }
    std::fs::write(nested.join("README.md"), WINFSP_LOWER_LAYER_CONTENT)
        .expect("seed lower-layer README");
    let add = Command::new("git")
        .args(["add", "README.md"])
        .current_dir(&nested)
        .status()
        .expect("git add");
    assert!(add.success(), "git add failed in nested repo");
    let commit = Command::new("git")
        .args(["commit", "--quiet", "-m", "initial"])
        .current_dir(&nested)
        .status()
        .expect("git commit");
    assert!(commit.success(), "git commit failed in nested repo");

    (tmp, nested)
}

/// Core assertion for the WinFsp transport, run once per public
/// spelling of the provider.
///
/// Property under test (two halves, one launch):
///
///  1. **A process launched inside the sandbox can resolve its own
///     current directory.**  Per
///     `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
///     § "Drive-Shaped Branch Layout", the launcher installs a
///     per-process DOS device map redirecting the workspace's drive
///     letter to the branch root and sets the child's CWD to the
///     ORIGINAL host path.  When that is skipped, the child is
///     instead started at the raw WinFsp backing path
///     `<mount>\branches\<id>\<drive-relative-workspace>`, where
///     Git-for-Windows' `getcwd()` fails outright:
///
///     ```text
///     === phase: csources-clone ===
///     fatal: unable to get current working directory: No such file or directory
///     Error: Sandboxed command exited with code 128
///     ```
///
///     That is verbatim the `sandbox-agentharborfs-winfsp-*` bench-nim
///     failure.  The probe therefore mirrors the bench's shape:
///     `git rev-parse --show-toplevel` in the workspace root, then a
///     freshly-created subdirectory + `git init` (the
///     `ah_git_init_fetch_checkout` opening at
///     `bench/scripts/builtin/bench-nim-bootstrap.sh`).
///
///  2. **Writes made inside the sandbox do not appear on the host.**
///     The same device map is what routes in-workspace I/O into the
///     branch overlay; without it, absolute-host-path writes have
///     nothing standing between them and NTFS.
fn assert_winfsp_sandbox_resolves_cwd_without_leaking(provider: &str) {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let (_workspace_guard, ws_path) = nested_multi_repo_workspace();

    let marker = format!(
        "_winfsp_leak_{}_{}.txt",
        provider.replace('-', "_"),
        std::process::id()
    );
    let fresh_dir = format!("_winfsp_fresh_{}", std::process::id());
    let bash_cmd = format!(
        "set -euo pipefail\n\
         cat README.md\n\
         git rev-parse --show-toplevel\n\
         mkdir -p '{fresh_dir}'\n\
         cd '{fresh_dir}'\n\
         git init -q\n\
         git rev-parse --git-dir\n\
         cd ..\n\
         printf 'sandbox-only\\n' > '{marker}'\n\
         echo WINFSP_CWD_OK"
    );

    let (rc, stdout, stderr) = run_sandbox(&ah, &ws_path, provider, &bash_cmd, &control_path);
    let log_path = write_sandbox_capture_log("winfsp_cwd", &stdout, &stderr);

    assert_eq!(
        rc,
        0,
        "`ah sandbox --fs-snapshots {provider}` exited non-zero ({rc}). \
         The sandboxed child could not resolve its own working directory: the \
         WinFsp per-process device map was not installed, so the child was \
         launched at the raw `<mount>\\branches\\<id>\\...` backing path \
         instead of its original host path (see \
         specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md \
         § \"Drive-Shaped Branch Layout\"). This is the \
         `sandbox-agentharborfs-winfsp-*` bench-nim failure \
         (`fatal: unable to get current working directory`). \
         Full capture: {}.\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
    );
    assert!(
        stdout.contains(WINFSP_LOWER_LAYER_CONTENT),
        "the sandbox could not read the workspace's own `README.md` through \
         the branch overlay. The WinFsp host's overlay lower-root is not the \
         sandboxed repo — the nested-sub-repo detection trap fixed by pinning \
         `--workspace-root` to the launcher's explicit repo (see \
         `ah_fs_snapshots::winfsp_host::resolve_host_workspace_root`). \
         Full capture: {}.\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
    );
    assert!(
        stdout.contains("WINFSP_CWD_OK"),
        "the WinFsp cwd probe did not run to completion. \
         Full capture: {}.\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
    );

    let leaked_marker = ws_path.join(&marker);
    assert!(
        !leaked_marker.exists(),
        "ISOLATION VIOLATION: `{marker}` written inside the \
         `--fs-snapshots {provider}` sandbox leaked to the host workspace at \
         {}. With the WinFsp overlay device map installed, an in-workspace \
         write must land in the AgentHarborFS branch, never on host NTFS. \
         Full capture: {}.\nstderr:\n{stderr}",
        leaked_marker.display(),
        log_path.display(),
    );
    let leaked_dir = ws_path.join(&fresh_dir);
    assert!(
        !leaked_dir.exists(),
        "ISOLATION VIOLATION: the directory `{fresh_dir}` created (and \
         `git init`-ed) inside the `--fs-snapshots {provider}` sandbox leaked \
         to the host workspace at {}. \
         Full capture: {}.\nstderr:\n{stderr}",
        leaked_dir.display(),
        log_path.display(),
    );
}

/// Regression for the `sandbox-agentharborfs-winfsp*` bench-nim cells, in the
/// spelling the bench harness actually sends.
///
/// `bench/ah_bench.py`'s `_FS_PROVIDER_ALIASES` maps its
/// `agentharborfs-winfsp` cell label onto `--fs-snapshots agentharborfs-fuse`, so
/// this is the exact CLI invocation the failing cells produced.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_fuse_child_resolves_own_cwd_without_leaking() {
    assert_winfsp_sandbox_resolves_cwd_without_leaking("agentharborfs-fuse");
}

/// Same property via the Windows-facing `agentharborfs-winfsp` spelling that
/// `FsSnapshotsType::AgentHarborFsFuse` documents as an accepted alias.
///
/// This also pins the alias being reachable at all: it was declared
/// under `#[cfg_attr(feature = "clap", ...)]` in a crate that has no
/// `clap` feature, so clap rejected `agentharborfs-winfsp` with "invalid
/// value" even though the variant's doc comment advertises it.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_winfsp_alias_child_resolves_own_cwd_without_leaking() {
    assert_winfsp_sandbox_resolves_cwd_without_leaking("agentharborfs-winfsp");
}

// ── Read-only passthrough on the redirected drive ───────────────────
//
// The per-process device map redirects an ENTIRE DOS drive letter into
// the AgentHarborFS branch root, so it is not only the workspace that arrives
// at the WinFsp adapter — the toolchain, sibling checkouts and package
// caches on that same drive do too.  On the bench machine the workspace
// is `D:\ah\dev\...` and the compiler is
// `D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe`.
//
// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.1 requires
// the sandbox to "present the host filesystem at its usual drive letters
// and paths", and §5.2 classifies non-workspace locations as
// **"Read-only passthrough — Read-only host access after policy
// approval"**; only **Workspace** roots get "full overlay, writable,
// session-local upper".
//
// Those are two invariants that must hold SIMULTANEOUSLY, and it is
// trivially easy to satisfy either one by breaking the other:
//
//   (a) resolving non-workspace paths to `NotFound` makes the whole drive
//       vanish except the workspace — the build loses its compiler;
//   (b) resolving them to a writable host handle turns the device map
//       into a write-through hole onto the filesystem the sandbox exists
//       to protect.
//
// The test below asserts both in a single launch.

/// Sentinel written into the out-of-workspace "toolchain" fixture.
const PASSTHROUGH_SENTINEL: &str = "PASSTHROUGH_TOOLCHAIN_SENTINEL_OK";

/// Render a Windows path for a Git-Bash command line.  MSYS accepts
/// `C:/dir/file` verbatim and does not mangle it the way it mangles a
/// leading `/c` argument, so forward slashes are the safe spelling.
fn bash_path(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Build a directory that stands in for `D:\blocksense-dev-deps\...`:
/// outside the workspace, but on the SAME drive — hence inside the
/// redirected drive letter.  Both this and the workspace come from
/// `std::env::temp_dir()`, so they are on one volume by construction.
///
/// Contains a data file (read passthrough) and a real, multi-DLL Windows
/// executable copied out of System32 (execute passthrough — the loader
/// must resolve both the image and its imports through the redirected
/// drive).
fn out_of_workspace_toolchain() -> Option<(tempfile::TempDir, PathBuf, PathBuf)> {
    let dir = tempfile::tempdir().expect("toolchain tempdir");
    let marker = dir.path().join("toolchain-marker.txt");
    std::fs::write(&marker, PASSTHROUGH_SENTINEL).expect("seed toolchain marker");

    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let source = PathBuf::from(&system_root).join("System32").join("whoami.exe");
    if !source.exists() {
        return None;
    }
    let tool = dir.path().join("toolchain-tool.exe");
    std::fs::copy(&source, &tool).expect("copy toolchain executable");
    Some((dir, marker, tool))
}

/// Both halves of the drive-shaped-branch contract, in one sandbox run.
fn assert_passthrough_reachable_and_read_only(provider: &str) {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };
    let Some((_tools_guard, marker, tool)) = out_of_workspace_toolchain() else {
        tracing::warn!("[skip] no System32 executable available to build the toolchain fixture");
        return;
    };
    let tools_dir = marker.parent().expect("toolchain dir").to_path_buf();

    let ah = ah_binary_path();
    let ws_guard = fresh_git_workspace();
    let ws_path = ws_guard.path().to_path_buf();

    let ws_leak = format!("_passthrough_ws_leak_{}.txt", std::process::id());
    let host_write_probe = tools_dir.join(format!("_passthrough_write_{}.txt", std::process::id()));

    let bash_cmd = format!(
        "set -uo pipefail\n\
         cat '{marker}'\n\
         echo\n\
         '{tool}' > /dev/null || {{ echo TOOLCHAIN_EXEC_FAILED; exit 21; }}\n\
         echo TOOLCHAIN_EXEC_OK\n\
         printf 'sandbox-only\\n' > '{ws_leak}' || {{ echo WORKSPACE_WRITE_FAILED; exit 22; }}\n\
         if printf 'x' > '{write_probe}' 2>/dev/null; then \
         echo PASSTHROUGH_WRITE_ALLOWED; else echo PASSTHROUGH_WRITE_REFUSED; fi\n\
         echo PROBE_DONE",
        marker = bash_path(&marker),
        tool = bash_path(&tool),
        write_probe = bash_path(&host_write_probe),
    );

    let (rc, stdout, stderr) = run_sandbox(&ah, &ws_path, provider, &bash_cmd, &control_path);
    let log_path = write_sandbox_capture_log("winfsp_passthrough", &stdout, &stderr);

    // ── (a) reachability ────────────────────────────────────────────
    assert_eq!(
        rc,
        0,
        "`ah sandbox --fs-snapshots {provider}` exited {rc}. Full capture: {}.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
    );
    assert!(
        stdout.contains(PASSTHROUGH_SENTINEL),
        "the sandbox could not READ {} — a path outside the workspace but on the \
         drive the per-process device map redirects. \
         specs/Sandboxing/Local-Sandboxing-on-Windows.md 5.2 classifies these \
         as read-only passthrough and 5.1 requires the host filesystem to stay \
         present at its usual drive letters and paths; resolving them to NotFound \
         instead makes the whole drive vanish except the workspace, which severs \
         the toolchain (on the bench machine: \
         D:\\blocksense-dev-deps\\mingw-gcc\\bin\\gcc.exe). \
         Full capture: {}.\nstdout:\n{stdout}\nstderr:\n{stderr}",
        marker.display(),
        log_path.display(),
    );
    assert!(
        stdout.contains("TOOLCHAIN_EXEC_OK"),
        "the sandbox could not EXECUTE {} — a real Windows binary at a \
         non-workspace path on the redirected drive. Reading a file is not enough: \
         the image and every one of its imported DLLs are resolved by the loader \
         through the same redirected drive letter. \
         Full capture: {}.\nstdout:\n{stdout}\nstderr:\n{stderr}",
        tool.display(),
        log_path.display(),
    );
    assert!(
        stdout.contains("PROBE_DONE"),
        "the passthrough probe did not run to completion. Full capture: {}.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
    );

    // ── (b) isolation ───────────────────────────────────────────────
    let leaked = ws_path.join(&ws_leak);
    assert!(
        !leaked.exists(),
        "ISOLATION VIOLATION: `{ws_leak}` written inside the \
         `--fs-snapshots {provider}` sandbox reached the host workspace at {}. \
         An in-workspace write must land in the AgentHarborFS branch, never on host NTFS. \
         Full capture: {}.\nstderr:\n{stderr}",
        leaked.display(),
        log_path.display(),
    );
    assert!(
        !host_write_probe.exists(),
        "ISOLATION VIOLATION: a write to {} — a read-only passthrough location per \
         Local-Sandboxing-on-Windows.md 5.2 — reached the real host filesystem. \
         Making non-workspace paths reachable must not make them writable; that \
         would turn the whole-drive device map into a write-through hole onto the \
         filesystem the sandbox exists to protect. \
         Full capture: {}.\nstdout:\n{stdout}\nstderr:\n{stderr}",
        host_write_probe.display(),
        log_path.display(),
    );
    assert_eq!(
        std::fs::read_to_string(&marker).expect("re-read toolchain marker"),
        PASSTHROUGH_SENTINEL,
        "the out-of-workspace toolchain fixture was MODIFIED by the sandbox run"
    );
}

/// Regression for the two halves of the drive-shaped branch layout, in
/// the provider spelling the bench harness sends
/// (`bench/ah_bench.py`'s `agentharborfs-winfsp` cell maps onto
/// `--fs-snapshots agentharborfs-fuse`).
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_fuse_passthrough_is_reachable_and_read_only() {
    assert_passthrough_reachable_and_read_only("agentharborfs-fuse");
}

/// Same contract in `agentharborfs-interpose` mode.
///
/// This is the regression gate for the 2026-07-30 defect that made every
/// interpose sandbox die at image load with `STATUS_DLL_NOT_FOUND`
/// (0xC0000135, surfaced by `ah` as
/// `Sandboxed command exited with code -1073741515`).
///
/// History: the interpose safety net pointed the *whole* workspace drive
/// letter at `\Device\AgentHarborFsSafetyNet_<id>` — a device that deliberately
/// does not exist.  While the per-process device map was inert (its NT
/// handles were closed immediately after creation, so the object manager
/// unlinked the drive name again — see `DeviceMapHandles` in
/// `crates/ah-sandbox-windows/src/device_map_per_process.rs`) that
/// redirect silently did nothing and the gap was invisible.  `4746bd2ce`
/// fixed the handle lifetime and made the map live, at which point the
/// unreachable target took down every path on that drive: `bash.exe`, its
/// MSYS runtime DLLs, and the injected `agentharborfs_interpose_shim.dll`
/// itself.  Nothing ran, so no shim hook, daemon request or log line ever
/// happened — the failure was upstream of the entire interpose mechanism.
///
/// Reaching this test through `assert_passthrough_reachable_and_read_only`
/// is deliberate: it asserts the *positive* contract (non-workspace paths
/// on the redirected drive stay readable AND executable) rather than one
/// specific error code, so any future redirect target that severs the
/// drive fails here regardless of which status the loader reports.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_passthrough_is_reachable_and_read_only() {
    assert_passthrough_reachable_and_read_only("agentharborfs-interpose");
}

// ── Concurrency: many processes, one sandbox, one daemon ─────────────
//
// The Nim bootstrap benchmark is the workload that exposed everything in
// this file, and its defining property is *concurrency*: `koch` drives
// `nim`, which spawns one `gcc.exe` per generated C file — dozens at a
// time — and every one of them carries the injected shim and talks to the
// single per-session `agentharborfs-daemon` over one named pipe.
//
// Nothing in the suite exercised that.  Every other test here runs a
// single sandboxed `bash -c` doing a handful of sequential operations, so
// a defect that only appears when N shim instances hammer one daemon
// (pipe-instance exhaustion, a shared map keyed by something that
// collides, an accept-loop window with no listening instance) is
// invisible to them and shows up only as a 15-minute benchmark that dies
// at a different phase on every run.
//
// The failure signature such a defect produces is specific: the shim maps
// "daemon unreachable / transport failure / unexpected response" onto
// Win32 `ERROR_GEN_FAILURE` (31) — see
// `crates/agentharborfs-interpose-shim/src/windows/error_map.rs` and
// `specs/AgentHarborFS/Windows-FS-Hooks.md:100` — which `FormatMessage`
// renders as "A device attached to the system is not functioning."  The
// test therefore asserts on both the per-operation exit statuses AND the
// absence of that text, so a partially-swallowed transport failure cannot
// pass as success.

/// Number of concurrent shell chains the concurrency probe runs.  Chosen
/// to exceed a typical core count so the chains genuinely overlap rather
/// than being serialized by the scheduler.
const CONCURRENCY_CHAINS: usize = 16;

/// File operations per chain.  Each iteration spawns four short-lived
/// child processes (`cat`, `cp`, `mv`, `rm`), each of which loads the
/// shim and performs its own daemon handshake, so the probe drives on the
/// order of `CONCURRENCY_CHAINS * CONCURRENCY_ITERS * 4` connections.
const CONCURRENCY_ITERS: usize = 12;

/// The `FormatMessage` rendering of Win32 `ERROR_GEN_FAILURE` (31), which
/// is the code the shim returns for daemon-unreachable / transport
/// failure.  Asserting on the text (not the numeric code) is what a
/// sandboxed `bash` actually surfaces via `strerror`.
const ERROR_GEN_FAILURE_TEXT: &str = "device attached to the system is not functioning";

/// Marker a failing operation inside the probe prints, and the exact
/// string both captured streams are searched for.
///
/// The probe script must NOT contain this string literally.  `ah agent
/// sandbox` runs under `scripts/run-test-suite.sh`, which exports
/// `AGENTHARBORFS_INTERPOSE_LOG=1`, and the shim's per-process `dll-loaded` line
/// logs the child's full command line to stderr — so a script that spells
/// the marker out puts it into `stderr` on every single run and the
/// stderr half of the assertion can never be satisfied, no matter how
/// healthy the sandbox is.  [`concurrency_failure_marker_pieces`] splits
/// it so the shell reassembles the marker at runtime while the command
/// line the shim echoes contains only the two halves.
const CONCURRENCY_FAILURE_MARKER: &str = "OP_FAILED";

/// The two halves of [`CONCURRENCY_FAILURE_MARKER`], as the probe script
/// spells them.  Concatenating adjacent quoted strings is plain POSIX
/// shell word construction (`"OP_""FAILED"` is one word, `OP_FAILED`), so
/// the emitted marker is byte-identical to the constant while the script
/// text is not.
///
/// Asserted equal to the constant by
/// `concurrency_marker_is_not_spelled_literally_in_the_probe` below, so
/// the two can never drift apart.
fn concurrency_failure_marker_pieces() -> (&'static str, &'static str) {
    ("OP_", "FAILED")
}

/// Many concurrent processes doing file I/O inside a single
/// `agentharborfs-interpose` sandbox must all succeed.
///
/// Regression gate for concurrency-dependent daemon/transport defects.
/// See the module comment above for why a single-process probe cannot
/// catch them.
#[test]
#[serial_test::parallel(env)]
fn windows_sandbox_agentharborfs_interpose_concurrent_processes_all_succeed() {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let ws_guard = fresh_git_workspace();
    let ws_path = ws_guard.path().to_path_buf();

    // Each chain runs in its own subshell (`( … ) &`) so operations within
    // a chain stay ordered while the chains themselves overlap.  Every
    // failing operation prints a distinct marker AND makes its chain exit
    // non-zero, so a failure is visible both in the aggregate status and
    // in the captured output.
    let (marker_head, marker_tail) = concurrency_failure_marker_pieces();
    let bash_cmd = format!(
        "set -uo pipefail\n\
         m=\"{marker_head}\"\"{marker_tail}\"\n\
         mkdir -p concurrent || {{ echo MKDIR_FAILED; exit 30; }}\n\
         for i in $(seq 1 {chains}); do\n\
         (\n\
         rc=0\n\
         for j in $(seq 1 {iters}); do\n\
         f=\"concurrent/f_${{i}}_${{j}}.txt\"\n\
         printf 'payload %s %s\\n' \"$i\" \"$j\" > \"$f\" || {{ echo \"$m write $f\"; rc=1; }}\n\
         cat \"$f\" > /dev/null || {{ echo \"$m read $f\"; rc=1; }}\n\
         cp \"$f\" \"$f.copy\" || {{ echo \"$m copy $f\"; rc=1; }}\n\
         mv \"$f.copy\" \"$f.moved\" || {{ echo \"$m rename $f\"; rc=1; }}\n\
         rm -f \"$f.moved\" || {{ echo \"$m unlink $f\"; rc=1; }}\n\
         done\n\
         exit $rc\n\
         ) &\n\
         done\n\
         failed=0\n\
         for p in $(jobs -p); do wait \"$p\" || failed=$((failed+1)); done\n\
         echo \"CONCURRENCY_DONE failed_chains=$failed\"\n\
         exit $failed",
        chains = CONCURRENCY_CHAINS,
        iters = CONCURRENCY_ITERS,
    );
    // Self-check: if the probe script ever spells the marker literally
    // again, the stderr half of the assertion below silently becomes
    // impossible to satisfy.  Catch that here instead of debugging a
    // permanently red test.
    assert!(
        !bash_cmd.contains(CONCURRENCY_FAILURE_MARKER),
        "the probe script must not contain the literal marker \
         `{CONCURRENCY_FAILURE_MARKER}` — the shim logs the child's full \
         command line to stderr under AGENTHARBORFS_INTERPOSE_LOG=1, so a literal \
         occurrence makes the stderr assertion below unsatisfiable.  \
         Script:\n{bash_cmd}"
    );

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        &ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );
    let log_path = write_sandbox_capture_log("interpose_concurrency", &stdout, &stderr);
    let log_size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

    assert!(
        stdout.contains("CONCURRENCY_DONE"),
        "the concurrency probe never reached its final marker, so the \
         sandboxed shell died partway through {chains} concurrent chains \
         instead of completing them.  Full capture: {} ({log_size} bytes).\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        chains = CONCURRENCY_CHAINS,
    );
    assert!(
        !stdout.contains(CONCURRENCY_FAILURE_MARKER)
            && !stderr.contains(CONCURRENCY_FAILURE_MARKER),
        "at least one file operation failed while {chains} chains ran \
         concurrently against a single agentharborfs-daemon.  Each chain on its \
         own passes, so this is a concurrency defect in the shim-to-daemon \
         transport or in per-connection daemon state — not a path-routing \
         bug.  Full capture: {} ({log_size} bytes).\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        chains = CONCURRENCY_CHAINS,
    );
    let gen_failure = stdout.to_ascii_lowercase().contains(ERROR_GEN_FAILURE_TEXT)
        || stderr.to_ascii_lowercase().contains(ERROR_GEN_FAILURE_TEXT);
    assert!(
        !gen_failure,
        "an operation reported Win32 ERROR_GEN_FAILURE (31) — \
         \"{ERROR_GEN_FAILURE_TEXT}\".  That code is reserved by \
         `crates/agentharborfs-interpose-shim/src/windows/error_map.rs` for \
         'daemon unreachable / transport failure / unexpected response' \
         (specs/AgentHarborFS/Windows-FS-Hooks.md:100), so seeing it here \
         means a shim instance lost its daemon connection under \
         concurrency.  Full capture: {} ({log_size} bytes).\n\
         stdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
    );
    assert_eq!(
        rc,
        0,
        "`ah sandbox --fs-snapshots agentharborfs-interpose` exited {rc} \
         running {chains} concurrent file-I/O chains.  Full capture: {} \
         ({log_size} bytes).\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
        chains = CONCURRENCY_CHAINS,
    );
}

/// The two halves the probe script prints must reassemble into exactly the
/// string the assertion searches for — otherwise a real
/// `OP_FAILED` line would be printed under a different name and the
/// concurrency probe would report success while operations failed.
#[test]
#[serial_test::parallel(env)]
fn concurrency_marker_is_not_spelled_literally_in_the_probe() {
    let (head, tail) = concurrency_failure_marker_pieces();
    assert_eq!(
        format!("{head}{tail}"),
        CONCURRENCY_FAILURE_MARKER,
        "the probe's marker halves must concatenate to the exact string the \
         assertion greps for, or a genuine operation failure would go \
         unnoticed"
    );
    // Neither half may already contain the whole marker, which is what
    // makes the shim's echoed command line free of it.
    assert!(!head.contains(CONCURRENCY_FAILURE_MARKER));
    assert!(!tail.contains(CONCURRENCY_FAILURE_MARKER));
}

// ─────────────────────────────────────────────────────────────────────────
// T4 — "Interpose zero-overhead"
// ─────────────────────────────────────────────────────────────────────────

/// Size of the T4 payload.
///
/// T4 says "large file".  The property that makes the size matter is that
/// the mapped view in leg 4 must span many pages, so that a mapping served
/// by the WinFsp adapter produces a large, unmistakable number of `Read`
/// callbacks instead of possibly zero.  32 MiB is 8192 pages — far past
/// that threshold — while staying bounded enough that even a
/// catastrophically slow (fully adapter-served) run finishes inside
/// nextest's per-test budget for this binary and reports the real
/// assertion rather than a timeout.
const T4_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;

/// One parsed snapshot of the WinFsp host's operation counters.
///
/// `seq` is the publisher's monotonic snapshot number; it is what lets
/// [`read_op_counters_quiesced`] distinguish "nothing happened" from "we
/// read the same stale file twice".
#[derive(Clone)]
struct OpCounterSnapshot {
    seq: u64,
    counters: std::collections::BTreeMap<String, u64>,
    raw: String,
}

impl OpCounterSnapshot {
    fn get(&self, key: &str) -> u64 {
        // A missing key is a harness bug (the producer emits every
        // counter unconditionally), and returning 0 would silently turn a
        // renamed counter into a passing assertion.
        *self.counters.get(key).unwrap_or_else(|| {
            panic!(
                "WinFsp op-counter `{key}` absent from the snapshot — did \
                 `crates/agentharborfs-winfsp-host/src/op_counters.rs` rename it? \
                 Snapshot was:\n{}",
                self.raw
            )
        })
    }
}

/// Parse a counters file produced by
/// `crates/agentharborfs-winfsp-host/src/op_counters.rs`.
///
/// Returns `None` while the file is absent — the host writes its first
/// snapshot during startup, but the caller may look before the write
/// lands.
fn read_op_counters(path: &std::path::Path) -> Option<OpCounterSnapshot> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut seq = None;
    let mut counters = std::collections::BTreeMap::new();
    for line in raw.lines() {
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "seq" => seq = value.parse::<u64>().ok(),
            // Non-numeric metadata rows; kept out of `counters` so a
            // typo'd counter name cannot be satisfied by one of them.
            "pid" | "mount" | "watch" => {}
            _ => {
                if let Ok(n) = value.parse::<u64>() {
                    counters.insert(key.to_string(), n);
                }
            }
        }
    }
    Some(OpCounterSnapshot {
        seq: seq?,
        counters,
        raw,
    })
}

/// Read counters once the mount has gone quiet.
///
/// The publisher rewrites the file every 100 ms, so "quiet" is provable
/// rather than guessed: two snapshots with *different* `seq` values and
/// *identical* counters mean no callback ran in the interval between
/// them.  That removes the sleep-and-hope pattern that would otherwise
/// make this assertion flaky in both directions.
///
/// Panics on timeout: a mount that never stops serving operations after
/// the sandbox child has exited is itself a finding, not a reason to
/// proceed with an unreliable number.
fn read_op_counters_quiesced(path: &std::path::Path, test_name: &str) -> OpCounterSnapshot {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut previous: Option<OpCounterSnapshot> = None;
    loop {
        if let Some(current) = read_op_counters(path) {
            if let Some(prev) = &previous {
                if current.seq != prev.seq && current.counters == prev.counters {
                    return current;
                }
            }
            previous = Some(current);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{test_name}: WinFsp operation counters at {} never quiesced within 30 s \
             after the sandbox child exited.  Either the counters file is not being \
             written (check the host's stderr log) or the mount is still serving \
             operations with no client left.",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Count occurrences of `needle` across every per-process shim log file
/// in `log_dir`.
///
/// Mirrors the marker-counting shape already used by the § 5.10
/// pass-through-respelling probe: the shim writes one file per process
/// (`crates/agentharborfs-interpose-shim/src/windows/log.rs`, "Sinks"), so
/// a whole process tree's behaviour is the sum over the directory.
fn count_shim_log_marker(log_dir: &std::path::Path, needle: &str) -> usize {
    let mut total = 0usize;
    if let Ok(entries) = std::fs::read_dir(log_dir) {
        for entry in entries.flatten() {
            if let Ok(text) = std::fs::read_to_string(entry.path()) {
                total += text.matches(needle).count();
            }
        }
    }
    total
}

/// **Task 1 regression + measurement**: an interpose session whose § 5.8
/// safety net is off must not transit the WinFsp adapter *at all* — and
/// with the safety net on, it must, with pass-through dominating.
///
/// ## What was wrong
///
/// `crates/ah-fs-snapshots/src/agentharborfs.rs` gated its mode dispatch
/// to `#[cfg(any(target_os = "macos", target_os = "linux"))]`, so the
/// Windows block ran for **every** mode and never read `self.mode`. An
/// interpose session therefore always mounted a WinFsp volume and always
/// returned an `exec_path` inside a branch under it, whether or not
/// anything was going to redirect traffic there. Measured with these same
/// counters (see `docs/AgentHarborFS-Overhead-Research-Log.md`,
/// 2026-09-16): of ~99.4 ms of adapter time in a single interpose
/// session, **~76 % went to `BranchPassthrough`** — host objects
/// *outside* the workspace, reached only because a DOS device map
/// re-points a whole drive *letter* and never a *subtree*.
///
/// ## What this test pins, in both directions
///
/// Both arms run in **one test, back to back, against one dedicated
/// host**, which makes the comparison contention-matched and makes the
/// non-vacuity argument structural rather than asserted:
///
///  * **Safety net OFF** — zero adapter operations. Not "few": zero. With
///    no device map there is nothing to route traffic to the mount, so an
///    interpose session must not create or touch one. Before the fix this
///    arm still spawned a host, created a branch, and left a second
///    `FsCore` with a disjoint upper layer behind it.
///  * **Safety net ON** (the default, and the posture-preserving one) —
///    adapter operations *must* appear, and pass-through must dominate
///    their time. That is what stops the first assertion from passing
///    because the counters are dead, and it is the number
///    `docs/AgentHarborFS-Overhead-Research-Log.md` tracks.
///
/// ## Isolation note, deliberately recorded next to the assertion
///
/// The OFF arm is **not** the default and must not become one. Without
/// the redirect, a syscall that escapes the shim's hook coverage reaches
/// the **host workspace** rather than the session's overlay.
/// `Local-Sandboxing-on-Windows.md:303` does name the hooks as the
/// primary mechanism in this mode, and
/// `e2e_windows_sandbox_interpose_no_safety_net_still_isolates` pins that
/// they hold — but the shim has a known, still-open coverage hole (Cygwin
/// `fork()` overwrites Detours' entry-point stub; the fix in
/// `windows/resume_hook.rs` is still dead code), so the net stays on by
/// default and this arm is an explicit opt-in.
#[test]
#[serial_test::serial(env)]
fn e2e_windows_sandbox_interpose_safety_net_off_bypasses_the_adapter_entirely() {
    let _env = env_snapshot::EnvSnapshot::take();
    const TEST: &str = "interpose_safety_net_off_bypasses_the_adapter_entirely";

    let Some(_shared) = resolve_agentharborfs_control_path() else {
        skip(
            TEST,
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let unique = rand_u64();

    // Diagnostics must live off the workspace's drive: with the net ON
    // that drive is redirected into the branch, so a counters file there
    // would be served through the very adapter we are measuring.
    let diag_root = shim_log_root(ws_path).join(format!("ah-t1-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&diag_root)
        .unwrap_or_else(|err| panic!("create diagnostics dir {}: {err}", diag_root.display()));
    let counters_path = diag_root.join("winfsp-op-counters.txt");

    // A DEDICATED host on its own drive letter. Two reasons, both
    // load-bearing: the counters are enabled by an environment variable
    // read at host startup (the shared per-user host may be running
    // without it), and — observed on this machine — the shared mount can
    // be owned by an unrelated project's host pinned to an unrelated
    // `--workspace-root`, in which case counted traffic would not belong
    // to this test at all.

    let host = {
        let _counters_env = EnvGuard::set(
            "AGENTHARBORFS_WINFSP_OP_COUNTERS",
            &counters_path.to_string_lossy(),
        );
        let extra_args = vec![
            std::ffi::OsString::from("--workspace-root"),
            ws_path.as_os_str().to_os_string(),
        ];
        let Some(host) = start_dedicated_winfsp_host(TEST, &extra_args) else {
            return;
        };
        host
    };
    let control_path = host.control_path();

    // Sum of every unsuffixed callback counter: the adapter's total
    // operation count. The `_passthrough` / `_overlay` / `_watched`
    // siblings are subsets and would double-count.
    const TOP_LEVEL_OPS: &[&str] = &[
        "get_security_by_name",
        "open",
        "create",
        "cleanup",
        "close",
        "flush",
        "get_file_info",
        "read",
        "write",
        "read_directory",
        "set_delete",
        "set_file_size",
        "set_basic_info",
        "rename",
        "get_dir_info_by_name",
        "get_volume_info",
        "set_volume_label",
        "control",
        "get_security",
        "set_security",
        "overwrite",
    ];
    fn total_ops(s: &OpCounterSnapshot) -> u64 {
        TOP_LEVEL_OPS.iter().map(|k| s.get(k)).sum()
    }

    // A workload that unambiguously touches the workspace through the
    // shim: create a file, read it back, and stat it. Small and fast —
    // the property under test is *where the operations go*, not throughput.
    let probe = format!("t1-probe-{unique}.txt");
    let bash_cmd = format!(
        "set -e; printf 'task1' > {p}; test -f {p}; cat {p}; ls -1 . >/dev/null; echo T1_DONE",
        p = bash_single_quote(&probe)
    );

    assert!(
        read_op_counters(&counters_path).is_some(),
        "{TEST}: the dedicated WinFsp host published no counter snapshot to {}. \
         Either AGENTHARBORFS_WINFSP_OP_COUNTERS did not reach the child or the \
         host could not write there.",
        counters_path.display()
    );
    // Take the baseline from a **quiesced** snapshot, not a bare read.
    //
    // The publisher rewrites the snapshot every 100 ms, so a plain read
    // taken right after `WinFspHost::start_with_args` returns can still be
    // describing a moment before the host's own readiness probe — which
    // opens the mount's control file and therefore costs one `open`, two
    // `get_file_info`, two `get_volume_info`, a `cleanup` and a `close`.
    // Those 8 operations then get attributed to whichever arm runs first,
    // and the OFF arm's "zero adapter operations" assertion fails by
    // exactly the host's own startup cost. Measured: 8 operations, all
    // `*_overlay`, none `*_passthrough`.
    //
    // This is the campaign's own measurement hazard in miniature — the
    // number was real, the thing it measured was not what it was
    // attributed to. Waiting for quiescence makes the baseline describe a
    // settled host.
    let baseline = read_op_counters_quiesced(&counters_path, TEST);

    // ── Arm A: safety net OFF ──────────────────────────────────────────
    let (rc_off, stdout_off, stderr_off) = {
        let _net = EnvGuard::set("AGENTHARBORFS_INTERPOSE_SAFETY_NET", "0");
        run_sandbox_with_env(
            &ah,
            ws_path,
            "agentharborfs-interpose",
            &bash_cmd,
            &control_path,
            &[],
            SandboxNetwork::Isolated,
        )
    };
    let log_off = write_sandbox_capture_log(&format!("{TEST}_net_off"), &stdout_off, &stderr_off);
    assert_eq!(
        rc_off,
        0,
        "{TEST}: the safety-net-OFF workload exited {rc_off}; a failed workload cannot \
         support a zero-adapter-operations conclusion.  Capture: {}\nstdout:\n{stdout_off}\n\
         stderr:\n{stderr_off}",
        log_off.display()
    );
    assert!(
        stdout_off.contains("T1_DONE") && stdout_off.contains("task1"),
        "{TEST}: the safety-net-OFF workload did not complete (missing T1_DONE / payload), \
         so zero adapter operations would be vacuous.  Capture: {}",
        log_off.display()
    );

    let after_off = read_op_counters_quiesced(&counters_path, TEST);
    let ops_off = total_ops(&after_off) - total_ops(&baseline);

    // ── Arm B: safety net ON (the default) ─────────────────────────────
    let before_on = after_off.clone();
    let (rc_on, stdout_on, stderr_on) = {
        let _net = EnvGuard::set("AGENTHARBORFS_INTERPOSE_SAFETY_NET", "1");
        run_sandbox_with_env(
            &ah,
            ws_path,
            "agentharborfs-interpose",
            &bash_cmd,
            &control_path,
            &[],
            SandboxNetwork::Isolated,
        )
    };
    let log_on = write_sandbox_capture_log(&format!("{TEST}_net_on"), &stdout_on, &stderr_on);
    assert_eq!(
        rc_on,
        0,
        "{TEST}: the safety-net-ON workload exited {rc_on}.  Capture: {}\nstdout:\n{stdout_on}\n\
         stderr:\n{stderr_on}",
        log_on.display()
    );

    let after_on = read_op_counters_quiesced(&counters_path, TEST);
    let ops_on = total_ops(&after_on) - total_ops(&before_on);

    // Pass-through share of adapter TIME, over the callbacks that carry a
    // pass-through/overlay split. This is the number
    // `docs/AgentHarborFS-Overhead-Research-Log.md` tracks: the fraction
    // of the adapter's work spent on host objects outside the workspace,
    // dragged in by the whole-drive redirect.
    const SPLIT_OPS: &[&str] = &[
        "get_security_by_name",
        "open",
        "get_file_info",
        "read",
        "write",
        "read_directory",
    ];
    let split_total_ns: u64 = SPLIT_OPS
        .iter()
        .map(|k| after_on.get(&format!("{k}_ns")) - before_on.get(&format!("{k}_ns")))
        .sum();
    let passthrough_ns: u64 = SPLIT_OPS
        .iter()
        .map(|k| {
            after_on.get(&format!("{k}_passthrough_ns"))
                - before_on.get(&format!("{k}_passthrough_ns"))
        })
        .sum();
    let passthrough_share = if split_total_ns == 0 {
        0.0
    } else {
        (passthrough_ns as f64) * 100.0 / (split_total_ns as f64)
    };

    diag(&format!(
        "[{TEST}] adapter operations for an identical workspace workload: \
         safety net OFF = {ops_off}, safety net ON = {ops_on}.  \
         With the net ON, pass-through accounted for {passthrough_ns} ns of \
         {split_total_ns} ns ({passthrough_share:.1} %) of the split-capable \
         callbacks' time."
    ));

    // ── Assertions ─────────────────────────────────────────────────────

    // Non-vacuity first: the ON arm must have produced traffic, or the
    // OFF arm's zero says nothing about where traffic went.
    assert!(
        ops_on > 0,
        "{TEST}: the safety-net-ON arm produced {ops_on} adapter operations, so the \
         counters pipeline is dead and the OFF arm's zero is not a measurement.\n\
         ON snapshot:\n{}",
        after_on.raw
    );

    assert_eq!(
        ops_off,
        0,
        "{TEST}: an interpose session with AGENTHARBORFS_INTERPOSE_SAFETY_NET=0 drove \
         {ops_off} WinFsp adapter operations.  With no device map installed there is \
         nothing that should route any path through the mount, so the session must not \
         create or touch one at all.\n\
         This is the defect `ah-fs-snapshots`'s Windows mode dispatch fixed: the \
         Windows arm used to ignore `self.mode` entirely and mount a WinFsp volume \
         for every transport, so an interpose session paid for a host process, a \
         second FsCore with a disjoint upper layer, and a branch nothing resolved \
         through.\n\
         Same workload with the net ON drove {ops_on} operations, so the counters are \
         live.\nOFF snapshot:\n{}\nCapture: {}",
        after_off.raw,
        log_off.display()
    );

    // And pin the reason the net is expensive, so a regression that makes
    // the ON arm suddenly cheap (or suddenly overlay-dominated) is visible
    // rather than silently changing what the campaign is measuring.
    assert!(
        passthrough_share > 50.0,
        "{TEST}: with the safety net ON, pass-through accounted for only \
         {passthrough_share:.1} % of the split-capable callbacks' adapter time \
         ({passthrough_ns} of {split_total_ns} ns).  The § 5.8 redirect points a whole \
         DRIVE LETTER at the branch root, so out-of-workspace traffic on that drive is \
         expected to dominate (76 % measured in the research log).  A large change \
         here means the redirect's scope changed and the overhead attribution in \
         `docs/AgentHarborFS-Overhead-Research-Log.md` needs revisiting.\n\
         ON snapshot:\n{}",
        after_on.raw
    );

    drop(host);
    let _ = std::fs::remove_dir_all(&diag_root);
}

/// **T8. Large file, no reflink** —
/// `specs/AgentHarborFS/AgentHarborFS-Core-Testing.md`:19:
///
/// > Interpose open on big file where no reflink exists →
/// > `FORWARDING_UNAVAILABLE`; same app can still open via mount and
/// > read; later writer creates upper; subsequent interpose opens (on
/// > same path) now succeed (size no longer matters).
///
/// ## Why this could not previously exist on Windows
///
/// `FsCore::fd_open_windows_resolve` had a single size gate that returned
/// `FsError::Unsupported`, which `agentharborfs-daemon`'s `windows_fd_open`
/// mapped to `EIO`. There was no `FORWARDING_UNAVAILABLE` on Windows at
/// all — the string appears only in the Unix shim — so a first open of a
/// file over `interpose.max_copy_bytes` was a hard application error with
/// no route to the mount. The spec was right and the code was wrong; the
/// code now implements the specified ladder (clone → bounded copy →
/// decline) and the decline travels on its own errno.
///
/// ## How the mount is reached without a real syscall
///
/// The shim does **not** respell the path. With the § 5.8 device map
/// installed, the original Win32 path resolves through `\??\<drive>` into
/// the AgentHarborFS branch, so passing the declined open through to the
/// unhooked API *is* an open "via the mount". The shim verifies the
/// redirect is live in its own process before doing so and fails closed
/// otherwise — see `agentharborfs-interpose-shim`'s
/// `windows::kbp_fallback`. That verification is why this test runs with
/// the safety net ON: the fallback is only legal when the map exists.
///
/// ## Three independent witnesses, so it cannot pass vacuously
///
///  1. the application reads the **correct bytes** — T8's own requirement;
///  2. the shim log carries `req=KbpFallback` naming the file, proving the
///     daemon really declined and the fallback route was taken rather
///     than copy-up quietly succeeding;
///  3. the adapter's `read_watched` counter for that file is **non-zero**,
///     proving the bytes came through the mount. This is the exact
///     inverse of T4's assertion on a *forwarded* file, and the pair is
///     what pins that the two routes are distinguishable at all.
#[test]
#[serial_test::serial(env)]
fn e2e_windows_sandbox_interpose_t8_declined_forwarding_falls_back_to_the_mount() {
    let _env = env_snapshot::EnvSnapshot::take();
    const TEST: &str = "interpose_t8_declined_forwarding_falls_back_to_the_mount";
    // Comfortably over the threshold below, and small enough to be read
    // by a bash **builtin** — see the workload note below for why no
    // subprocess may be involved.
    const T8_PAYLOAD_BYTES: usize = 64 * 1024;
    const T8_MAX_COPY_BYTES: usize = 1024;

    let Some(_shared) = resolve_agentharborfs_control_path() else {
        skip(
            TEST,
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let unique = rand_u64();

    // The lower-layer file: written on the host BEFORE the session, so the
    // sandboxed open is genuinely a *first interposed open* of a
    // lower-only file, which is the case the ladder governs.
    let target_name = format!("t8-big-{unique}.bin");
    // Printable, newline-free ASCII: the workload reads the file into a
    // bash variable, which cannot hold NUL bytes, and `read -N` must not
    // be tripped up by line structure.
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let payload: Vec<u8> = (0..T8_PAYLOAD_BYTES).map(|i| ALPHABET[i % ALPHABET.len()]).collect();
    std::fs::write(ws_path.join(&target_name), &payload)
        .unwrap_or_else(|err| panic!("{TEST}: seed the lower-layer file: {err}"));
    let expected_head = String::from_utf8(payload[..24].to_vec()).unwrap();
    let expected_tail = String::from_utf8(payload[T8_PAYLOAD_BYTES - 24..].to_vec()).unwrap();

    let diag_root = shim_log_root(ws_path).join(format!("ah-t8-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&diag_root)
        .unwrap_or_else(|err| panic!("create diagnostics dir {}: {err}", diag_root.display()));
    let counters_path = diag_root.join("winfsp-op-counters.txt");

    let host = {
        let _counters_env = EnvGuard::set(
            "AGENTHARBORFS_WINFSP_OP_COUNTERS",
            &counters_path.to_string_lossy(),
        );
        let _watch_env = EnvGuard::set("AGENTHARBORFS_WINFSP_OP_COUNTERS_WATCH", &target_name);
        let extra_args = vec![
            std::ffi::OsString::from("--workspace-root"),
            ws_path.as_os_str().to_os_string(),
        ];
        let Some(host) = start_dedicated_winfsp_host(TEST, &extra_args) else {
            return;
        };
        host
    };
    let control_path = host.control_path();

    assert!(
        read_op_counters(&counters_path).is_some(),
        "{TEST}: the dedicated WinFsp host published no counter snapshot to {}",
        counters_path.display()
    );
    // Quiesced, for the same reason as the sibling safety-net test: the
    // publisher lags the host's own readiness probe by up to 100 ms.
    let baseline = read_op_counters_quiesced(&counters_path, TEST);
    assert_eq!(
        baseline.get("read_watched"),
        0,
        "{TEST}: the baseline already attributes reads to `{target_name}`, so the watch \
         substring is matching unrelated paths.\n{}",
        baseline.raw
    );

    // **The workload must open and read the file from the top-level bash
    // process itself — no subprocess, no command substitution.**
    //
    // Not a stylistic choice. The KBP fallback is gated on the §5.8
    // device map being live in the *calling* process, and writing this
    // test discovered (see `docs/AgentHarborFS-Overhead-Research-Log.md`)
    // that a grandchild spawned through MSYS2 bash did **not** have it:
    // `AGENTHARBORFS_DEVICE_MAP_DIRECTORY` was absent from the shim's
    // `PROPAGATED_ENV_VARS`, MSYS2 dropped it, and the shim's DllMain
    // self-bind then had no directory to bind. Such a process saw its
    // workspace drive resolve to `\Device\HarddiskVolumeN` — the HOST
    // volume — so the shim correctly **refused** the fallback rather than
    // escaping the sandbox. That propagation hole is now closed, and pinned
    // by `e2e_windows_sandbox_interpose_escape_census_leaves_nothing_unclassified`
    // (every shimmed process must report `status=bound`). This test still
    // keeps the whole T8 sequence in one process, so that it tests T8 and
    // nothing about propagation: a regression there must fail the census
    // test, not masquerade as a T8 failure here.
    //
    // `exec 3< file` applies the redirection to the current shell (no
    // fork) and `read` is a builtin, so the open, the decline, the
    // fallback and the read all happen in the one process the launcher
    // installed the map on.
    let bash_cmd = format!(
        "set -e; \
         exec 3< {p}; \
         data=''; \
         read -r -N {n} data <&3 || true; \
         exec 3<&-; \
         echo T8_LEN=${{#data}}; \
         echo T8_HEAD=${{data:0:24}}; \
         echo T8_TAIL=${{data: -24}}; \
         echo T8_DONE",
        p = bash_single_quote(&target_name),
        n = T8_PAYLOAD_BYTES,
    );

    // Two knobs make the decline reachable on a host whose workspace
    // volume supports block cloning (a ReFS Dev Drive), where the clone
    // rung would otherwise always succeed and the last rung of the ladder
    // would be unreachable end-to-end:
    //   * no reflink anywhere in this session, and
    //   * a bounded-copy budget the payload exceeds.
    // Both reach the interpose daemon through its inherited environment.
    // The safety net is left at its default (ON) because the KBP fallback
    // is only permitted when the device map is verifiably live.
    let (rc, stdout, stderr, log_dir) = {
        let _no_reflink = EnvGuard::set("AGENTHARBORFS_DISABLE_REFLINK", "1");
        let _budget = EnvGuard::set(
            "AGENTHARBORFS_INTERPOSE_MAX_COPY_BYTES",
            &T8_MAX_COPY_BYTES.to_string(),
        );
        run_sandbox_with_shim_log_files(
            &ah,
            ws_path,
            "agentharborfs-interpose",
            &bash_cmd,
            &control_path,
            TEST,
        )
    };

    let log_path = write_sandbox_capture_log(TEST, &stdout, &stderr);
    let kbp_fallbacks = count_shim_log_marker(&log_dir, "req=KbpFallback");
    let unavailable = count_shim_log_marker(&log_dir, "req=KbpFallbackUnavailable");
    let final_counters = read_op_counters_quiesced(&counters_path, TEST);
    let read_watched = final_counters.get("read_watched") - baseline.get("read_watched");

    diag(&format!(
        "[{TEST}] req=KbpFallback={kbp_fallbacks}, req=KbpFallbackUnavailable={unavailable}, \
         adapter read_watched for `{target_name}`={read_watched}"
    ));

    assert_eq!(
        rc,
        0,
        "{TEST}: the T8 workload exited {rc}.  Per \
         `AgentHarborFS-Core-Testing.md`:19 a declined forward must NOT fail the \
         application — the same app must still be able to open the file via the \
         mount.  Before the ladder was implemented this was a hard EIO.  \
         Capture: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display()
    );

    // Witness 1: correct bytes. Length plus both ends — enough to catch a
    // truncated, offset-shifted or empty read, which is what a broken
    // fallback would produce.
    for marker in [
        format!("T8_LEN={T8_PAYLOAD_BYTES}"),
        format!("T8_HEAD={expected_head}"),
        format!("T8_TAIL={expected_tail}"),
        "T8_DONE".to_string(),
    ] {
        assert!(
            stdout.contains(&marker),
            "{TEST}: expected `{marker}` in the workload output — the bytes read \
             through the mount must match the lower-layer file exactly.  \
             Capture: {}\nstdout:\n{stdout}",
            log_path.display()
        );
    }

    // Witness 2: the decline really happened and took the fallback route.
    assert!(
        kbp_fallbacks > 0,
        "{TEST}: no `req=KbpFallback` line in the shim log, so `fd_open` never \
         declined — the open was satisfied by copy-up instead and this run did not \
         exercise T8 at all.  Check that AGENTHARBORFS_DISABLE_REFLINK and \
         AGENTHARBORFS_INTERPOSE_MAX_COPY_BYTES={T8_MAX_COPY_BYTES} reached the \
         interpose daemon (it logs the latter on stderr when set).  \
         Shim logs: {}\nCapture: {}",
        log_dir.display(),
        log_path.display()
    );

    // Witness 3: the bytes came through the adapter, i.e. through the
    // mount — the exact inverse of T4's zero on a forwarded file.
    assert!(
        read_watched > 0,
        "{TEST}: the adapter served {read_watched} read callbacks for `{target_name}`, \
         but a declined forward must be satisfied BY THE MOUNT \
         (`AgentHarborFS-Core.md:54`).  Zero here with a non-zero \
         `req=KbpFallback` count would mean the fallback resolved somewhere other \
         than the AgentHarborFS branch — which on a workspace drive means the HOST, \
         i.e. a sandbox escape.\nCounters:\n{}\nCapture: {}",
        final_counters.raw,
        log_path.display()
    );

    // Tightness: with the workload confined to the one process the
    // launcher installed the device map on, no open of this file may take
    // the fail-closed branch. A non-zero count means either the launcher
    // stopped handing over AGENTHARBORFS_INTERPOSE_KBP_DEVICE/_DRIVE, or
    // the top-level child lost its device map — both of which turn a
    // recoverable per-file fallback back into a hard application error.
    assert_eq!(
        unavailable,
        0,
        "{TEST}: {unavailable} opens took the fail-closed \
         `req=KbpFallbackUnavailable` branch.  Grep the shim logs for \
         `hook=kbp_fallback` — it records the gate's decision with the expected and \
         actual `QueryDosDeviceW` targets.  Shim logs: {}\nCapture: {}",
        log_dir.display(),
        log_path.display()
    );

    drop(host);
    let _ = std::fs::remove_dir_all(&diag_root);
    let _ = std::fs::remove_dir_all(&log_dir);
}

/// **T4. Interpose zero-overhead** —
/// `specs/AgentHarborFS/AgentHarborFS-Core-Testing.md`:15:
///
/// > Under shim, open→write→read→mmap large file; assert **no adapter
/// > read/write callbacks**; contents correct.
///
/// ## What this protects, and why it matters even though WinFsp ships
///
/// The WinFsp transport (`--fs-snapshots agentharborfs`) is the Windows
/// path intended for end users, and interpose mode is not a competing
/// product path.  Interpose mode's value is as a **measurement
/// instrument**: `AgentHarborFS-Core.md`:51-53 has `fd_open` return a
/// *transferable upper handle* "duplicated via `DuplicateHandle` to shim
/// process", after which the kernel — not any user-mode filesystem —
/// serves the I/O.  That splits the cost of `FsCore` (which both
/// transports share) from the cost of the *transport*.  It is the only
/// tool available for attributing AgentHarborFS's overhead to one or the
/// other, and therefore for knowing whether making WinFsp fast is an
/// adapter problem or a core problem.
///
/// An instrument only works if it is clean.  If a shimmed process's file
/// data is served by adapter callbacks, then interpose mode is measuring
/// the WinFsp path and the split it exists to provide is unavailable.
/// **That is what this test checks**: not a product regression, but
/// whether the instrument still isolates what it claims to isolate.  See
/// `docs/AgentHarborFS-Overhead-Research-Log.md`.
///
/// ## Why the assertion is per-file
///
/// It would be wrong to assert that the adapter served *no* reads at all.
/// A Windows interpose session installs a per-process device map that
/// redirects the workspace's **whole drive letter** at the AgentHarborFS
/// branch root (§ 5.8, and the 2026-07-30 decision record in
/// `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`),
/// and a DOS device map redirects a drive letter, never a subtree (§ 5.10).
/// So the adapter also serves the sandboxed process tree's own image loads
/// and DLL page-ins from that drive — reads that have nothing to do with
/// the file T4 is about.
///
/// The counters therefore carry a `*_watched` split keyed on a path
/// substring (`AGENTHARBORFS_WINFSP_OP_COUNTERS_WATCH`), and the assertion
/// is exact: **zero** adapter read/write callbacks *for the T4 file*.  It
/// is not a threshold and must not be turned into one.
///
/// ## Why it cannot pass vacuously
///
/// Three independent guards:
///
///  1. the probe exits non-zero unless every leg ran and the bytes
///     round-tripped, and the test asserts each `T4_*` marker — so
///     "contents correct" is checked, not assumed;
///  2. the shim's own hook log must contain at least one
///     `req=FdOpen` line naming the T4 file, proving the open really was
///     forwarded to the daemon rather than never happening;
///  3. the adapter must have served *some* traffic overall (`open` grew),
///     proving the counters plumbing is live and a zero `read_watched` is
///     a measurement rather than a dead pipe.
///
/// ## Diagnostics
///
/// The full counter snapshot is printed unconditionally, including the
/// per-callback `*_ns` latency totals.  Two things in it are the primary
/// evidence for `docs/AgentHarborFS-Overhead-Research-Log.md`:
///
///  * the **passthrough/overlay split** — how much of the mount's traffic
///    is § 5.2 row-3 read-only passthrough dragged in by the whole-drive
///    redirect (traffic the sandbox decided not to mediate at all) versus
///    workspace-overlay traffic;
///  * the **count ÷ time quotient** — the per-operation cost of the WinFsp
///    path, which is the number the product has to drive down.  A
///    workload-level figure like O2's ~18 ms per `test -f` cannot say
///    whether that is one expensive adapter call or forty cheap ones;
///    these counters can.
#[test]
#[serial_test::serial(env)]
fn e2e_windows_sandbox_interpose_t4_zero_overhead_no_adapter_data_callbacks() {
    let _env = env_snapshot::EnvSnapshot::take();
    const TEST: &str = "t4_zero_overhead_no_adapter_data_callbacks";

    // Environment gate, identical in shape to every other WinFsp-dependent
    // test in this file: if WinFsp itself is unavailable there is no
    // adapter to observe.  Anything that fails AFTER this point is a real
    // defect and is asserted, not skipped.
    let Some(_shared_control_path) = resolve_agentharborfs_control_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let probe_path = PathBuf::from(env!("CARGO_BIN_EXE_t4_zero_overhead_probe"));
    assert!(
        probe_path.exists(),
        "t4_zero_overhead_probe binary not found at {} — did Cargo build it? \
         See the [[bin]] declaration in crates/ah-cli/Cargo.toml.",
        probe_path.display(),
    );

    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // A name unique per run, used verbatim as the counters' watch
    // substring.  It must not collide with any other path the adapter
    // serves, or unrelated traffic would be attributed to the T4 file and
    // the assertion would fail for the wrong reason.
    let unique = rand_u64();
    let target_name = format!("t4-zero-overhead-{unique}.bin");

    // The counters file must live on a drive the sandbox does NOT redirect
    // — `shim_log_root` already encodes and enforces that rule for the
    // shim's log directory, and it applies identically here: a file on the
    // workspace's drive is exposed read-only through the branch and could
    // not be written by the host nor read back reliably by this test.
    let diag_root = shim_log_root(ws_path).join(format!("ah-t4-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&diag_root)
        .unwrap_or_else(|err| panic!("create T4 diagnostics dir {}: {err}", diag_root.display()));
    let counters_path = diag_root.join("winfsp-op-counters.txt");

    // A DEDICATED host on its own drive letter, rather than the shared
    // per-user mount: the counters are enabled by an environment variable
    // read at host startup, and the shared host may already have been
    // running (started by another test, or by a previous run) without it.
    // A private host is also the only way to be sure the counted traffic
    // belongs to this test.
    // `"Z:"` — no trailing separator — is the canonical WinFsp
    // mount-point argument.  Two traps were hit here and both are fixed
    // in `ah-fs-snapshots`, but they are worth knowing about because the
    // symptoms pointed nowhere near the cause:
    //
    //  * A bare `"Z:"` is a *drive-relative* path root, so
    //    `Path::new("Z:").join("branches")` yields `Z:branches`, not
    //    `Z:\branches`.  That used to propagate through `control_path()`
    //    → `mount_root` → `exec_path` → the branch root the sandbox walks
    //    up to → `nt_device_target_for_win32_path`, which emitted a
    //    malformed device target (`\Device\Volume{…}branches\<id>`, no
    //    separator) and killed the sandboxed child at image load with
    //    `STATUS_DLL_NOT_FOUND` (0xC0000135).  Now normalized centrally
    //    in `winfsp_host::control_path_for_mount`.
    //  * Spelling it `"Z:\\"` to dodge the first trap hit a second one:
    //    the host's command line was built as `"` + arg + `"`, and a
    //    trailing backslash escapes the closing quote per
    //    `CommandLineToArgvW`, so the host received one argument spelled
    //    `Z:" --workspace-root D:\…`.  Now fixed by
    //    `winfsp_host::quote_cmdline_arg`.

    let host = {
        // Set before the spawn: `spawn_host_isolated` builds the child's
        // environment block from `std::env::vars_os()`, so the host
        // inherits whatever is set here.  The guards restore the prior
        // values on drop; this test binary's nextest group is serialized
        // (`agentharborfs-interpose-singleton`), so the process-global
        // mutation cannot race a sibling test.
        let _counters_env = EnvGuard::set(
            "AGENTHARBORFS_WINFSP_OP_COUNTERS",
            &counters_path.to_string_lossy(),
        );
        let _watch_env = EnvGuard::set("AGENTHARBORFS_WINFSP_OP_COUNTERS_WATCH", &target_name);
        // `--workspace-root` pins the host's overlay lower root to this
        // workspace.  Without it the host re-derives a root from its own
        // CWD, which for a temp-dir workspace is wrong and makes every
        // in-branch read miss — see `WinFspHost::start_at_default_for_workspace`.
        let extra_args = vec![
            std::ffi::OsString::from("--workspace-root"),
            ws_path.as_os_str().to_os_string(),
        ];
        let Some(host) = start_dedicated_winfsp_host(TEST, &extra_args) else {
            return;
        };
        host
    };
    let control_path = host.control_path();

    // Baseline AFTER the host is up.  `op_counters::init` publishes a
    // zeroed snapshot during startup, so this must succeed; a missing file
    // means the host did not pick the variable up.
    let baseline = read_op_counters(&counters_path).unwrap_or_else(|| {
        panic!(
            "{TEST}: the dedicated WinFsp host did not publish an operation-counter \
             snapshot to {}.  Either AGENTHARBORFS_WINFSP_OP_COUNTERS did not reach \
             the child, or the host could not write there.  Check the host's stderr \
             log next to agentharborfs-winfsp-host.exe.",
            counters_path.display()
        )
    });
    assert_eq!(
        baseline.get("read_watched"),
        0,
        "{TEST}: baseline snapshot already attributes reads to the T4 file, which \
         cannot have been touched yet — the watch substring `{target_name}` is \
         matching unrelated paths.\n{}",
        baseline.raw,
    );

    // The workload: open → write → read → mmap the large file, inside the
    // sandbox, through the shim.
    let bash_cmd = format!(
        "{} {} {T4_PAYLOAD_BYTES}",
        bash_single_quote(&path_for_bash(&probe_path)),
        bash_single_quote(&target_name),
    );
    let (rc, stdout, stderr, log_dir) = run_sandbox_with_shim_log_files(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
        TEST,
    );

    let log_path = write_sandbox_capture_log(TEST, &stdout, &stderr);
    assert_eq!(
        rc,
        0,
        "{TEST}: the T4 probe exited {rc}.  Full capture: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        log_path.display(),
    );

    // "contents correct": every leg must have run and verified its bytes.
    let expected_markers = [
        "T4_TARGET=".to_string(),
        format!("T4_BYTES={T4_PAYLOAD_BYTES}"),
        format!("T4_WROTE={T4_PAYLOAD_BYTES}"),
        format!("T4_READ_OK={T4_PAYLOAD_BYTES}"),
        format!("T4_MMAP_OK={T4_PAYLOAD_BYTES}"),
        "T4_DONE".to_string(),
    ];
    for marker in &expected_markers {
        assert!(
            stdout.contains(marker),
            "{TEST}: probe stdout is missing `{marker}` — the open→write→read→mmap \
             chain did not complete, so a zero adapter-callback count would be \
             vacuous.  Full capture: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            log_path.display(),
        );
    }

    // Non-vacuity guard 2: the open really was forwarded to the daemon.
    // `req=FdOpen` is emitted only on the daemon-forward path
    // (`crates/agentharborfs-interpose-shim/src/windows/hooks.rs`); a
    // handed-back open logs `req=passthrough` instead.
    let mut forwarded_opens_of_target = 0usize;
    if let Ok(entries) = std::fs::read_dir(&log_dir) {
        for entry in entries.flatten() {
            if let Ok(text) = std::fs::read_to_string(entry.path()) {
                forwarded_opens_of_target += text
                    .lines()
                    .filter(|l| l.contains("req=FdOpen") && l.contains(&target_name))
                    .count();
            }
        }
    }
    let total_forwarded = count_shim_log_marker(&log_dir, "req=FdOpen");
    let total_passthrough = count_shim_log_marker(&log_dir, "req=passthrough");

    let final_counters = read_op_counters_quiesced(&counters_path, TEST);

    // Print the evidence before asserting, so a failing run carries the
    // whole picture and a passing run still records the H1 numbers.
    diag(&format!(
        "[{TEST}] shim hook log: req=FdOpen total={total_forwarded}, \
         req=FdOpen for `{target_name}`={forwarded_opens_of_target}, \
         req=passthrough total={total_passthrough}"
    ));
    diag(&format!(
        "[{TEST}] WinFsp adapter counters (final snapshot):\n{}",
        final_counters.raw
    ));

    assert!(
        forwarded_opens_of_target > 0,
        "{TEST}: the shim's hook log contains no `req=FdOpen` line naming \
         `{target_name}`, so the T4 file was never opened through FD forwarding. \
         A zero adapter read/write count would then prove nothing.  Shim logs are \
         in {}.  Full capture: {}",
        log_dir.display(),
        log_path.display(),
    );

    // Non-vacuity guard 3: the counters pipeline is live.
    assert!(
        final_counters.get("open") > baseline.get("open"),
        "{TEST}: the WinFsp adapter recorded no additional `open` callbacks for the \
         whole session, so the counters are not being updated and `read_watched == 0` \
         would be a dead pipe rather than a measurement.\n{}",
        final_counters.raw,
    );

    // ── The T4 assertion itself ────────────────────────────────────────
    //
    // Exact zero, per `AgentHarborFS-Core-Testing.md`:15.  Do not relax
    // this into a threshold: any non-zero value means the kernel was NOT
    // serving a forwarded handle for this file's data, which is the
    // architectural property T4 exists to pin.
    let read_watched = final_counters.get("read_watched") - baseline.get("read_watched");
    let write_watched = final_counters.get("write_watched") - baseline.get("write_watched");
    assert_eq!(
        (read_watched, write_watched),
        (0, 0),
        "T4 VIOLATED ({TEST}): the AgentHarborFS WinFsp adapter served \
         {read_watched} read and {write_watched} write callbacks for `{target_name}`, \
         but `specs/AgentHarborFS/AgentHarborFS-Core-Testing.md`:15 requires \
         NONE — under the shim, `fd_open` returns a transferable upper handle \
         (`AgentHarborFS-Core.md`:51-53) and the KERNEL is supposed to serve all data \
         I/O on it.\n\
         The shim DID forward {forwarded_opens_of_target} open(s) of this file \
         (req=FdOpen), so the data path diverged from the handle the open returned.\n\
         Consequence: interpose mode is no longer a clean measurement instrument — \
         any overhead number taken under it is measuring the WinFsp transport too, \
         so the FsCore-versus-transport split the campaign depends on cannot be \
         obtained until this is fixed.\n\
         Adapter counters:\n{}\n\
         Shim logs: {}\nFull capture: {}",
        final_counters.raw,
        log_dir.display(),
        log_path.display(),
    );

    // Tear the dedicated mount down before removing the directory its
    // counters file lives in, so the publisher thread cannot recreate it.
    drop(host);
    let _ = std::fs::remove_dir_all(&diag_root);
    let _ = std::fs::remove_dir_all(&log_dir);
}

// ─────────────────────────────────────────────────────────────────────────
// The escape census — what reaches the adapter without the shim having
// classified it
// ─────────────────────────────────────────────────────────────────────────

/// One parsed row of the adapter's escape census
/// (`crates/agentharborfs-winfsp-host/src/op_counters.rs`, `census`).
#[derive(Clone, Debug)]
struct CensusRow {
    total: u64,
    passthrough: u64,
    overlay: u64,
    /// Originating process id, or 0 for handle-scoped callbacks (`read`,
    /// `write`, `get_file_info`, `read_directory`) for which WinFsp
    /// exposes none.
    pid: u32,
    /// `<op>=<count>` pairs, zero-valued ops omitted.
    per_op: std::collections::BTreeMap<String, u64>,
    /// The adapter's virtual path, lower-cased.
    path: String,
}

/// A whole census snapshot: the header scalars plus the rows.
#[derive(Clone)]
struct Census {
    seq: u64,
    dropped_ops: u64,
    dropped_paths: u64,
    /// `census_total_<op>` header values, keyed by op name.
    totals: std::collections::BTreeMap<String, u64>,
    /// `census_pid_image=<pid>\t<ppid>\t<image>`: every originating
    /// process's parent (when known) and image, as the host resolved them
    /// on first sight.
    processes: std::collections::BTreeMap<u32, (Option<u32>, String)>,
    rows: Vec<CensusRow>,
    raw: String,
}

fn parse_census(path: &std::path::Path) -> Option<Census> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut seq = None;
    let mut dropped_ops = 0u64;
    let mut dropped_paths = 0u64;
    let mut totals = std::collections::BTreeMap::new();
    let mut processes = std::collections::BTreeMap::new();
    let mut rows = Vec::new();
    let mut in_rows = false;
    for line in raw.lines() {
        if line == "# rows" {
            in_rows = true;
            continue;
        }
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if !in_rows {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "census_seq" => seq = value.parse().ok(),
                "census_dropped_ops" => dropped_ops = value.parse().unwrap_or(0),
                "census_dropped_paths" => dropped_paths = value.parse().unwrap_or(0),
                "census_pid_image" => {
                    let mut fields = value.splitn(3, '\t');
                    if let (Some(pid), Some(ppid), Some(image)) =
                        (fields.next(), fields.next(), fields.next())
                    {
                        if let Ok(pid) = pid.parse::<u32>() {
                            processes.insert(pid, (ppid.parse::<u32>().ok(), image.to_string()));
                        }
                    }
                }
                other => {
                    if let Some(op) = other.strip_prefix("census_total_") {
                        totals.insert(op.to_string(), value.parse().unwrap_or(0));
                    }
                }
            }
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 6 {
            continue;
        }
        let per_op = f[4]
            .split(',')
            .filter(|s| !s.is_empty())
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), v.parse::<u64>().unwrap_or(0)))
            .collect();
        rows.push(CensusRow {
            total: f[0].parse().unwrap_or(0),
            passthrough: f[1].parse().unwrap_or(0),
            overlay: f[2].parse().unwrap_or(0),
            pid: f[3].parse().unwrap_or(0),
            per_op,
            path: f[5].to_string(),
        });
    }
    Some(Census {
        seq: seq?,
        dropped_ops,
        dropped_paths,
        totals,
        processes,
        rows,
        raw,
    })
}

/// Read the census once the mount has gone quiet, using the same
/// two-snapshots-with-different-`seq`-and-identical-content proof the
/// aggregate counters use.
///
/// The census publisher ticks once a second (its file is O(rows), not
/// O(1)), so this needs a longer deadline than
/// [`read_op_counters_quiesced`] to clear two ticks.
fn read_census_quiesced(path: &std::path::Path, test_name: &str) -> Census {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut previous: Option<Census> = None;
    loop {
        if let Some(current) = parse_census(path) {
            if let Some(prev) = &previous {
                // Compare the rendered body, not the header: `seq`
                // changes every tick by construction.
                let strip = |c: &Census| {
                    c.raw
                        .lines()
                        .filter(|l| !l.starts_with("census_seq="))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                if current.seq != prev.seq && strip(&current) == strip(prev) {
                    return current;
                }
            }
            previous = Some(current);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{test_name}: the escape census at {} never quiesced within 60 s after the \
             sandbox child exited.",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// How many times [`coherent_counters_and_census`] re-reads the pair before
/// it gives up on the mount ever settling.
///
/// Each attempt is itself bounded by the two quiescence readers' deadlines,
/// so this caps the total wait rather than adding a new open-ended one.  The
/// traffic it waits out is a handful of operations from host processes
/// reacting to the workload's process creations (see the function); every
/// 2026-10-08 run that needed a retry needed exactly one.  Ten attempts that
/// each see new operations mean the mount is not settling at all, which is
/// reported.
const COHERENT_READ_ATTEMPTS: usize = 10;

/// Read the aggregate counters and the escape census as **one cut**: a pair
/// that describes the same set of completed adapter callbacks.
///
/// The census-versus-aggregate identity compares two files written by two
/// publishers on two cadences (100 ms and ≥ 1 s,
/// `crates/agentharborfs-winfsp-host/src/op_counters.rs`).  Quiescing each
/// file on its own proves each is internally settled, not that they settled
/// at the same moment: reading the counters, then the census a second or
/// more later, lets any operation that lands in between appear in the
/// census only.  Such operations exist after the sandbox child has exited,
/// because the mount stays visible to host processes that react to the
/// workload's process creations: every census on this host carries rows
/// from `svchost.exe` and `MsMpEng.exe` naming the `.exe` images the
/// workload ran.  On 2026-10-08 the identity failed by 740 vs 738
/// `get_security_by_name` and 770 vs 767 `get_file_info`, census ahead each
/// time, while the counters and census files the host left behind agreed
/// exactly (740 = 740, 770 = 770) — the two reads had simply straddled late
/// operations.
///
/// So the census read is bracketed by two counters reads: if the counters
/// are identical before and after it, no callback completed in between, and
/// the census — rendered after the first counters read — describes the same
/// cut.  This does not assume the identity it is used to check: a callback
/// that bumped the census without its aggregate counter (or the reverse)
/// still makes the pair disagree, and that is still a failure.  If the
/// counters moved, the bracket's closing read becomes the next attempt's
/// opening read.
///
/// The two readers are parameters so the protocol can be unit-tested on a
/// scripted sequence of snapshots (see
/// `coherent_counters_and_census_waits_out_operations_between_the_two_reads`).
fn coherent_counters_and_census(
    mut read_counters: impl FnMut() -> OpCounterSnapshot,
    mut read_census: impl FnMut() -> Census,
    test_name: &str,
) -> (OpCounterSnapshot, Census) {
    let mut before = read_counters();
    for attempt in 1..=COHERENT_READ_ATTEMPTS {
        let census = read_census();
        let after = read_counters();
        if after.counters == before.counters {
            return (after, census);
        }
        let moved: Vec<String> = after
            .counters
            .iter()
            .filter(|(key, value)| before.counters.get(*key) != Some(*value))
            .map(|(key, value)| {
                format!(
                    "{key} {}→{value}",
                    before.counters.get(key).copied().unwrap_or(0)
                )
            })
            .collect();
        diag(&format!(
            "[{test_name}] adapter operations landed while the census was being read \
             (attempt {attempt}/{COHERENT_READ_ATTEMPTS}); re-reading so the two describe one \
             cut: {}",
            moved.join(", ")
        ));
        before = after;
    }
    panic!(
        "{test_name}: the WinFsp mount served new operations across each of \
         {COHERENT_READ_ATTEMPTS} consecutive census reads after the sandbox child exited, so \
         no coherent counters/census pair could be taken.  Something is still driving the \
         mount.  Last counters:\n{}",
        before.raw
    );
}

/// Scripted snapshots for the [`coherent_counters_and_census`] unit tests:
/// one counter and one census total, the shape of the 2026-10-08 failure.
fn scripted_counters(seq: u64, get_security_by_name: u64) -> OpCounterSnapshot {
    OpCounterSnapshot {
        seq,
        counters: [("get_security_by_name".to_string(), get_security_by_name)].into(),
        raw: format!("seq={seq}\nget_security_by_name={get_security_by_name}\n"),
    }
}

fn scripted_census(seq: u64, get_security_by_name: u64) -> Census {
    Census {
        seq,
        dropped_ops: 0,
        dropped_paths: 0,
        totals: [("get_security_by_name".to_string(), get_security_by_name)].into(),
        processes: Default::default(),
        rows: Vec::new(),
        raw: format!(
            "census_seq={seq}\ncensus_total_get_security_by_name={get_security_by_name}\n"
        ),
    }
}

/// Feed `coherent_counters_and_census` from fixed sequences, failing loudly
/// if it reads more snapshots than the scenario provides.
fn run_scripted_coherent_read(
    counters: Vec<OpCounterSnapshot>,
    census: Vec<Census>,
) -> (OpCounterSnapshot, Census) {
    let mut counters = counters.into_iter();
    let mut census = census.into_iter();
    coherent_counters_and_census(
        || counters.next().expect("read more counters snapshots than the scenario has"),
        || census.next().expect("read more census snapshots than the scenario has"),
        "coherent_counters_and_census unit",
    )
}

/// The 2026-10-08 failure, scripted: the counters settle at 738, two late
/// operations land, and the census is rendered after them at 740.  Read
/// once each, that pair is 738 vs 740 and the identity reports a census
/// defect that does not exist.  The bracket must see the counters move and
/// re-read until both sides describe the same cut.
#[test]
#[serial_test::parallel(env)]
fn coherent_counters_and_census_waits_out_operations_between_the_two_reads() {
    let (counters, census) = run_scripted_coherent_read(
        vec![
            scripted_counters(1, 738),
            scripted_counters(2, 740),
            scripted_counters(3, 740),
        ],
        vec![scripted_census(1, 740), scripted_census(2, 740)],
    );
    assert_eq!(counters.get("get_security_by_name"), 740);
    assert_eq!(census.totals["get_security_by_name"], 740);
}

/// The bracket must not launder a real defect: when the counters are still
/// between the two reads and the census disagrees with them, the census
/// recorded operations its aggregate counter did not (or the reverse), and
/// the pair is returned as is for the identity check to fail on.
#[test]
#[serial_test::parallel(env)]
fn coherent_counters_and_census_returns_a_settled_disagreement_unchanged() {
    let (counters, census) = run_scripted_coherent_read(
        vec![scripted_counters(1, 738), scripted_counters(2, 738)],
        vec![scripted_census(1, 740)],
    );
    assert_eq!(counters.get("get_security_by_name"), 738);
    assert_eq!(census.totals["get_security_by_name"], 740);
}

/// A mount that keeps serving operations across every attempt yields no
/// coherent pair, and that is reported rather than a pair from a moving
/// target.
#[test]
#[serial_test::parallel(env)]
#[should_panic(expected = "no coherent counters/census pair could be taken")]
fn coherent_counters_and_census_gives_up_on_a_mount_that_never_settles() {
    let counters = (0..=COHERENT_READ_ATTEMPTS as u64)
        .map(|n| scripted_counters(n + 1, 700 + n))
        .collect();
    let census = (0..COHERENT_READ_ATTEMPTS as u64)
        .map(|n| scripted_census(n + 1, 700 + n))
        .collect();
    run_scripted_coherent_read(counters, census);
}

/// Reduce a path to a **drive-relative, lower-cased, backslash** spelling
/// so the adapter's virtual paths and the shim's Win32 paths become
/// comparable.
///
/// The two sides name the same object completely differently:
///
/// * the adapter sees `\branches\<id>\blocksense-dev-deps\…\gcc.exe` —
///   the § 5.8 device map points the workspace's drive letter at the
///   branch root, and the branch presents the drive-shaped layout
///   (`specs/Public/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`,
///   "Drive-Shaped Branch Layout");
/// * the shim logs whatever the application passed —
///   `D:\blocksense-dev-deps\…\gcc.exe`, `\??\D:\…`, `\\?\D:\…`, or a
///   forward-slash spelling from an MSYS2 caller.
///
/// Stripping to the drive-relative tail is what makes the join possible
/// at all.  Returns `None` for a spelling that carries no drive-relative
/// tail (a relative path, a pipe name, a bare `-`), because such a name
/// cannot be matched against the adapter's side and must not be silently
/// treated as a match.
fn drive_relative_key(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.is_empty() || s == "-" {
        return None;
    }
    for prefix in [r"\??\", r"\\?\", r"\\.\"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    // `\branches\<id>\<tail>` — the adapter's spelling.
    if let Some(rest) = s
        .strip_prefix('\\')
        .and_then(|r| r.strip_prefix("branches\\").or_else(|| r.strip_prefix("branches/")))
    {
        let tail = rest.split_once(['\\', '/']).map(|(_, t)| t);
        return Some(match tail {
            Some(t) => without_trailing_separator(format!(
                "\\{}",
                t.replace('/', "\\").to_ascii_lowercase()
            )),
            // The branch root itself.
            None => "\\".to_string(),
        });
    }
    // `X:\<tail>` / `X:/<tail>` — a Win32 absolute path.
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let tail = s[2..].replace('/', "\\");
        if tail.is_empty() {
            return Some("\\".to_string());
        }
        if !tail.starts_with('\\') {
            // `X:foo` is drive-RELATIVE (per-drive current directory) and
            // cannot be resolved from here; refusing is the honest answer.
            return None;
        }
        return Some(without_trailing_separator(tail.to_ascii_lowercase()));
    }
    None
}

/// `\a\b\` names the same directory as `\a\b`: the adapter never reports a
/// trailing separator, while a caller probing a directory often passes one
/// (`GetFileAttributesW("…\bin\")`, and gcc's `bin/../lib/gcc/` after
/// normalisation).  Until 2026-09-24 the mismatch was masked: those rows were
/// also ancestors of some path the classifier canonicalised, so they were
/// credited to the shim's own I/O; with that walk gone they surfaced as
/// "unhooked".  The root stays `\`.
fn without_trailing_separator(key: String) -> String {
    let trimmed = key.trim_end_matches('\\');
    if trimmed.is_empty() {
        "\\".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Join key for a process IMAGE path, from either record.
///
/// The census host resolves images with `QueryFullProcessImageNameW` in its
/// *own* namespace, where an image opened through the redirected drive letter
/// is a path into the mount (`\Device\Volume{…}\branches\<id>\x\y.exe`); the
/// shim's `dll-loaded` line reports the sandbox-side spelling (`D:\x\y.exe`).
/// Both must fold to `\x\y.exe`.
fn image_key(image: &str) -> Option<String> {
    let lowered = image.replace('/', "\\");
    match lowered.to_ascii_lowercase().find(r"\branches\") {
        Some(idx) => drive_relative_key(&lowered[idx..]),
        None => drive_relative_key(&lowered),
    }
}

/// `\a\b\c` → `\`, `\a`, `\a\b`: the directories a classifier lookup
/// (`GetLongPathNameW` in shims before 2026-09-24) may open and enumerate
/// while resolving `\a\b\c`.
fn proper_ancestors(key: &str) -> Vec<String> {
    let parts: Vec<&str> = key.split('\\').filter(|p| !p.is_empty()).collect();
    (0..parts.len()).map(|i| format!("\\{}", parts[..i].join("\\"))).collect()
}

/// Hooks that name an executable without routing a file open.  An object
/// named only by these was *seen* by the shim but its I/O was not routed.
const PROCESS_HOOKS: &[&str] = &[
    "CreateProcessW",
    "CreateProcessA",
    "CreateProcessAsUserW",
    "CreateProcessAsUserA",
    "CreateProcess",
    "SearchPathW",
    "SearchPathA",
    "GetBinaryTypeW",
    "GetBinaryTypeA",
    "GetModuleFileNameW",
    "GetModuleFileNameA",
];

/// The shim's log names for its own classifier's file-system lookups, whose
/// nested opens pass the hooks' re-entrancy guard unlogged:
///
/// * `shim:short-name-lookup` — since 2026-09-24, one line per 8.3 lookup
///   `agentharborfs-interpose-shim`'s `windows/short_names.rs` makes.  They
///   are asked of the host volume, so normally none reaches the adapter;
///   `raw` is the spelling actually opened, which keeps the rare exception
///   (a redirected drive whose volume identity is unknown) attributable.
/// * `shim:GetLongPathNameW` — the unconditional canonicalisation the
///   lookups replaced; kept so logs from older shims still attribute
///   correctly.
const SHIM_CANONICALIZE_HOOKS: &[&str] = &["shim:short-name-lookup", "shim:GetLongPathNameW"];

/// What the interpose shim's per-process logs say about one sandbox run.
#[derive(Default)]
struct ShimInventory {
    /// `(pid, key)` named by a *file* hook in that process.
    file_named: std::collections::HashSet<(u32, String)>,
    /// Every key any process named through a file hook: the lenient join
    /// used for handle-scoped rows, which carry no originating pid.
    file_named_anywhere: std::collections::HashSet<String>,
    /// `(pid, key)` named only through a process hook.
    process_named: std::collections::HashSet<(u32, String)>,
    /// pid → proper ancestors of every path its classifier canonicalized.
    canon_ancestors: std::collections::HashMap<u32, std::collections::HashSet<String>>,
    canon_ancestors_anywhere: std::collections::HashSet<String>,
    /// creator pid → image keys of the processes it created (from the
    /// shim's `dll-loaded ppid= exe=` lines and the census process table).
    /// The kernel opens a new process's image inside `NtCreateUserProcess`
    /// in the CREATOR's context, so that is where the census attributes it.
    spawned: std::collections::HashMap<u32, std::collections::HashSet<String>>,
    /// pid → image basename, for every shimmed process.
    images: std::collections::BTreeMap<u32, String>,
    /// pid → `device-map status` token (`bound` / `failed` /
    /// `not-configured`), `None` when the log carries no such line.
    device_map: std::collections::BTreeMap<u32, Option<String>>,
    /// Workspace roots from the shims' `init … workdir=` lines.
    workdirs: std::collections::HashSet<String>,
    lines: usize,
}

/// Extract `key=<value>` from a shim log line whose value may contain
/// spaces, ending at ` <next>=` (or at end of line when `next` is `None`).
fn shim_log_field<'a>(line: &'a str, key: &str, next: Option<&str>) -> Option<&'a str> {
    let marker = format!(" {key}=");
    let start = line.find(&marker)? + marker.len();
    match next {
        None => Some(&line[start..]),
        Some(next) => {
            let end = line[start..].find(&format!(" {next}="))? + start;
            Some(&line[start..end])
        }
    }
}

fn harvest_shim_logs(log_dir: &std::path::Path) -> ShimInventory {
    let mut inv = ShimInventory::default();
    let Ok(entries) = std::fs::read_dir(log_dir) else {
        return inv;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // `agentharborfs-shim-<image>-<pid>.log` — see the shim's
        // `windows::log` module docs ("Sinks").
        let Some(stem) =
            name.strip_prefix("agentharborfs-shim-").and_then(|s| s.strip_suffix(".log"))
        else {
            continue;
        };
        let Some((image, pid_text)) = stem.rsplit_once('-') else {
            continue;
        };
        let Ok(file_pid) = pid_text.parse::<u32>() else {
            continue;
        };
        inv.images.insert(file_pid, image.to_ascii_lowercase());
        inv.device_map.entry(file_pid).or_insert(None);
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        for line in text.lines() {
            inv.lines += 1;
            // Per-line pid: an MSYS2 fork child can append to its parent's
            // file before the sink re-opens under its own name.
            let pid = shim_log_field(line, "pid", Some("tid"))
                .and_then(|p| p.parse::<u32>().ok())
                .unwrap_or(file_pid);
            let Some(hook) = shim_log_field(line, "hook", Some("raw")) else {
                if let Some(rest) = line.split_once(" dll-loaded ").map(|(_, r)| r) {
                    let ppid = shim_log_field(&format!(" {rest}"), "ppid", Some("exe"))
                        .and_then(|p| p.parse::<u32>().ok());
                    let exe = shim_log_field(&format!(" {rest}"), "exe", Some("cmdline"))
                        .and_then(image_key);
                    if let (Some(ppid), Some(exe)) = (ppid, exe) {
                        inv.spawned.entry(ppid).or_default().insert(exe);
                    }
                } else if line.contains(" device-map status ") {
                    let status = shim_log_field(line, "status", None)
                        .map(|s| s.split_whitespace().next().unwrap_or("").to_string());
                    // Worst status wins: Windows reuses pids, and a later
                    // bound process must not overwrite an earlier unbound
                    // one that shared its pid (and so its map entry).
                    let slot = inv.device_map.entry(pid).or_insert(None);
                    if slot.as_deref().is_none_or(|s| s == "bound") {
                        *slot = status;
                    }
                } else if line.contains(" init pid=") {
                    if let Some(wd) =
                        shim_log_field(line, "workdir", None).and_then(drive_relative_key)
                    {
                        inv.workdirs.insert(wd);
                    }
                }
                continue;
            };
            let raw = shim_log_field(line, "raw", Some("resolved")).unwrap_or("");
            let resolved = shim_log_field(line, "resolved", Some("req")).unwrap_or("");
            let req = shim_log_field(line, "req", None)
                .and_then(|r| r.split_whitespace().next())
                .unwrap_or("");
            // The shim's own I/O: the classifier's lookups (the old
            // `GetLongPathNameW` walk over the ancestors of every path it
            // canonicalized, or since 2026-09-24 its 8.3 lookups), and the staging
            // directories of a materialised workspace executable.  Both run
            // inside a hook, so their nested opens are not logged.
            let internal = if SHIM_CANONICALIZE_HOOKS.contains(&hook) {
                Some(raw)
            } else if req == "ExecMaterialize" {
                Some(resolved)
            } else {
                None
            };
            if let Some(key) = internal.and_then(drive_relative_key) {
                for ancestor in proper_ancestors(&key) {
                    inv.canon_ancestors.entry(pid).or_default().insert(ancestor.clone());
                    inv.canon_ancestors_anywhere.insert(ancestor);
                }
            }
            if SHIM_CANONICALIZE_HOOKS.contains(&hook) {
                continue;
            }
            for candidate in [raw, resolved] {
                if let Some(key) = drive_relative_key(candidate) {
                    if PROCESS_HOOKS.contains(&hook) {
                        inv.process_named.insert((pid, key));
                    } else {
                        inv.file_named_anywhere.insert(key.clone());
                        inv.file_named.insert((pid, key));
                    }
                }
            }
        }
    }
    inv
}

/// Does this path name an object the loader maps as an image?
///
/// The loader's inputs are the executable and the DLLs in its import
/// closure; `.mui` is its resource-satellite lookup and `.local` /
/// `.manifest` are its side-by-side probes, so they belong to the same
/// mechanism and are listed explicitly rather than folded in silently.
fn is_image_load_shaped(path: &str) -> bool {
    const IMAGE_SUFFIXES: &[&str] = &[".exe", ".dll", ".mui", ".manifest", ".local"];
    IMAGE_SUFFIXES.iter().any(|s| path.ends_with(s))
}

/// Why one adapter operation reached the adapter.  Mirrors the cause
/// taxonomy of `bench/escape_census.py`, which is the tool used on whole
/// builds; this test pins it on a small, exactly-joinable workload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum EscapeCause {
    /// A hook classified the object and handed it back to the real API,
    /// which resolved through the § 5.8 map (the § 5.10 consequence).
    Hooked,
    /// The shim generated it itself: its classifier's lookups, or the
    /// staging directories of a materialised executable.
    ShimSelf,
    /// The kernel's image open / page-in of a spawned process, inside
    /// `NtCreateUserProcess` in the creator's context — unhookable.
    SpawnImage,
    /// A DLL or other image-shaped object mapped by the loader without a
    /// hook naming it — e.g. the injected shim DLL itself, which is loaded
    /// before any hook exists.
    LoaderImage,
    /// An open of a workspace directory, with no data or enumeration, that
    /// no hook named: the process's current-directory handle, which ntdll
    /// opens while initialising the process — before the shim is loaded.
    StartupDirectory,
    /// Traffic from a process outside the sandbox tree (antivirus, the
    /// launcher) or adapter plumbing (the control file, the volume root).
    Outside,
    /// None of the above: an object a sandboxed process reached through
    /// the adapter without any hook classifying it.  The coverage gap.
    Unhooked,
}

/// Is `pid` a descendant of a shimmed process, per the parent pids the
/// census host recorded?  Bounded against pid-reuse cycles.
fn in_sandbox_tree(pid: u32, census: &Census, inv: &ShimInventory) -> bool {
    let mut current = census.processes.get(&pid).and_then(|(ppid, _)| *ppid);
    for _ in 0..64 {
        match current {
            Some(p) if p != 0 => {
                if inv.images.contains_key(&p) {
                    return true;
                }
                current = census.processes.get(&p).and_then(|(ppid, _)| *ppid);
            }
            _ => return false,
        }
    }
    false
}

/// Attribute every census row to one [`EscapeCause`].
fn classify_census(census: &Census, inv: &ShimInventory) -> Vec<(EscapeCause, CensusRow)> {
    // Parent/child pairs from both records: the shim knows its shimmed
    // children, the census host knows every originating process.
    let mut spawned = inv.spawned.clone();
    for (ppid, image) in census.processes.values() {
        if let (Some(ppid), Some(key)) = (ppid, image_key(image)) {
            spawned.entry(*ppid).or_default().insert(key);
        }
    }
    let spawned_anywhere: std::collections::HashSet<&String> = spawned.values().flatten().collect();
    let under_workdir =
        |key: &str| inv.workdirs.iter().any(|wd| key == wd || key.starts_with(&format!("{wd}\\")));
    let only_opens =
        |row: &CensusRow| row.per_op.keys().all(|op| op == "open" || op == "get_security_by_name");

    // First pass: pid-attributed rows.  Their startup-directory verdicts
    // feed the handle-scoped pass (a cwd handle is also queried by handle).
    let mut out = Vec::with_capacity(census.rows.len());
    let mut startup_dirs = std::collections::HashSet::new();
    for row in census.rows.iter().filter(|r| r.pid != 0) {
        let cause = match drive_relative_key(&row.path) {
            None => EscapeCause::Outside,
            Some(key) => {
                let spawned_here = spawned.get(&row.pid).is_some_and(|s| s.contains(&key));
                if spawned_here || inv.process_named.contains(&(row.pid, key.clone())) {
                    EscapeCause::SpawnImage
                } else if inv.file_named.contains(&(row.pid, key.clone())) {
                    EscapeCause::Hooked
                } else if inv.canon_ancestors.get(&row.pid).is_some_and(|a| a.contains(&key)) {
                    EscapeCause::ShimSelf
                } else if !inv.images.contains_key(&row.pid)
                    && !in_sandbox_tree(row.pid, census, inv)
                {
                    EscapeCause::Outside
                } else if is_image_load_shaped(&key) {
                    EscapeCause::LoaderImage
                } else if under_workdir(&key) && only_opens(row) {
                    startup_dirs.insert(key);
                    EscapeCause::StartupDirectory
                } else {
                    EscapeCause::Unhooked
                }
            }
        };
        out.push((cause, row.clone()));
    }
    for row in census.rows.iter().filter(|r| r.pid == 0) {
        let cause = match drive_relative_key(&row.path) {
            None => EscapeCause::Outside,
            Some(key) => {
                if spawned_anywhere.contains(&key) {
                    EscapeCause::SpawnImage
                } else if inv.file_named_anywhere.contains(&key) {
                    EscapeCause::Hooked
                } else if inv.canon_ancestors_anywhere.contains(&key) {
                    EscapeCause::ShimSelf
                } else if is_image_load_shaped(&key) {
                    EscapeCause::LoaderImage
                } else if startup_dirs.contains(&key) {
                    EscapeCause::StartupDirectory
                } else {
                    EscapeCause::Unhooked
                }
            }
        };
        out.push((cause, row.clone()));
    }
    out
}

/// The MinGW `gcc.exe` this host builds with, and its `bin` directory.
///
/// Deliberately not "whatever `gcc` is first on PATH": on this project's
/// Windows hosts the machine PATH can carry an unrelated, ancient `gcc`
/// (FPC's i386 2.95) that cannot compile a modern C file, and a failed
/// compile makes the census vacuous.  The DIY-toolchain layout is the one
/// `bench/scripts/builtin/bench-nim-bootstrap.sh` builds with, which is what
/// makes this test's shape the bench workload's shape.
fn mingw_gcc() -> Option<PathBuf> {
    let diy_root = std::env::var_os("AGENT_HARBOR_WINDOWS_DIY_INSTALL_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"D:\blocksense-dev-deps"));
    let mut versions: Vec<PathBuf> = std::fs::read_dir(diy_root.join("mingw-gcc"))
        .ok()?
        .flatten()
        .map(|e| e.path().join("mingw64").join("bin").join("gcc.exe"))
        .filter(|p| p.is_file())
        .collect();
    versions.sort();
    versions.pop()
}

/// **The escape census.** In `agentharborfs-interpose` mode with the § 5.8
/// safety net ON, why does each adapter operation reach the adapter?
///
/// ## Why the question matters more than the overhead it explains
///
/// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8 states the design
/// premise: "subst is NOT the primary isolation mechanism in
/// `agentharborfs-interpose` mode — the shim's hook coverage is."  The device
/// map is defence-in-depth.  But it points at the branch root — a working
/// overlay — so an operation that bypasses every hook silently *succeeds*
/// through it, and a hole in hook coverage is invisible.
/// `docs/AgentHarborFS-Overhead-Research-Log.md` attributes ~85 % of the
/// shipping posture's whole-build penalty on the Nim bootstrap to this
/// redirect; nothing before this test could say how much of that traffic
/// the hooks had classified and how much had never met a hook.
///
/// ## What this test asserts
///
///  1. **The census is an inventory, not a sample** — nothing dropped by the
///     bounded map, and the per-path rows sum *exactly* to the aggregate
///     counters of the same name.  That identity is also the observer-effect
///     argument: the census aggregates in the host process and publishes to
///     a path off the redirected drive, so it cannot itself generate adapter
///     traffic, and if it somehow did — or missed some — the sums disagree.
///  2. **Non-vacuity** — the workload really compiled and linked, the shim
///     really logged, and the adapter really served pass-through traffic.
///  3. **Every shimmed process bound the device map.** A process that did
///     not is outside the safety net entirely.  The workload includes an
///     MSYS2 program run by a forked `bash` — the class that loses
///     `AGENTHARBORFS_DEVICE_MAP_DIRECTORY` when the shim does not re-inject
///     it — so this is the regression test for that propagation hole, and
///     for the shim reporting its bind status at all.
///  4. **Nothing reaches the adapter unclassified.** Every operation from the
///     sandbox tree is hook-classified, generated by the shim's own
///     classifier, an image load (the kernel's inside `NtCreateUserProcess`,
///     or the loader's before any hook exists), or a process's startup
///     directory open.  Anything else is a hook-coverage gap, and the test
///     fails with the offending objects enumerated rather than a threshold.
///
/// ## Why a small real compile rather than a bench cell
///
/// The census has to be joined against the shim's **per-hook** log.  One
/// `gcc` compile-and-link is the bench workload's *shape* — a MinGW driver
/// on the redirected drive spawning `cc1` / `as` / `collect2` / `ld` — at a
/// scale where the join is exact and the test runs in seconds; the whole-
/// build census is produced with `bench/escape_census.py` (see the research
/// log).
#[test]
#[serial_test::serial(env)]
fn e2e_windows_sandbox_interpose_escape_census_leaves_nothing_unclassified() {
    let _env = env_snapshot::EnvSnapshot::take();
    const TEST: &str = "interpose_escape_census_leaves_nothing_unclassified";

    let Some(_shared) = resolve_agentharborfs_control_path() else {
        skip(
            TEST,
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    // A real C toolchain is the subject, not an implementation detail: the
    // census is about image loads and header/library traffic on the
    // redirected drive, and a shell-builtin workload has none.
    let Some(gcc) = mingw_gcc() else {
        skip(
            TEST,
            "no MinGW gcc under $AGENT_HARBOR_WINDOWS_DIY_INSTALL_ROOT\\mingw-gcc (default \
             D:\\blocksense-dev-deps) — the escape census needs a real compiler whose driver \
             spawns cc1/as/ld.",
        );
        return;
    };
    let gcc_bin = gcc.parent().expect("gcc.exe has a parent directory").to_path_buf();

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let unique = rand_u64();
    diag(&format!(
        "[{TEST}] workspace drive {:?}, gcc {} (drive {:?}). The image-load class is only \
         exercised when the two share a drive letter.",
        drive_letter_of(ws_path),
        gcc.display(),
        drive_letter_of(&gcc)
    ));

    // All diagnostics live off the workspace's drive.  With the net ON
    // that drive is redirected into the branch, so a counters/census file
    // there would be served through the very adapter under measurement —
    // and the shim's own log would be unwritable (§ 5.2 row 3 makes
    // non-workspace paths on that drive read-only).
    let diag_root =
        shim_log_root(ws_path).join(format!("ah-census-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&diag_root)
        .unwrap_or_else(|err| panic!("create diagnostics dir {}: {err}", diag_root.display()));
    let counters_path = diag_root.join("winfsp-op-counters.txt");
    let census_path = diag_root.join("winfsp-escape-census.tsv");
    let log_dir = diag_root.join("shim-logs");
    std::fs::create_dir_all(&log_dir)
        .unwrap_or_else(|err| panic!("create shim log dir {}: {err}", log_dir.display()));

    // A DEDICATED host, for the reason research-log hazard 18 records: the
    // shared per-user mount may be owned by an unrelated project's host
    // pinned to an unrelated `--workspace-root`, and the counters/census are
    // enabled by environment read at host startup, which a pre-existing host
    // will not have.  It also stays alive until this test drops it, so the
    // final snapshots are published — a host the sandbox spawns itself is
    // terminated without a flush.
    let host = {
        let _counters_env = EnvGuard::set(
            "AGENTHARBORFS_WINFSP_OP_COUNTERS",
            &counters_path.to_string_lossy(),
        );
        let _census_env = EnvGuard::set(
            "AGENTHARBORFS_WINFSP_OP_CENSUS",
            &census_path.to_string_lossy(),
        );
        let extra_args = vec![
            std::ffi::OsString::from("--workspace-root"),
            ws_path.as_os_str().to_os_string(),
        ];
        let Some(host) = start_dedicated_winfsp_host(TEST, &extra_args) else {
            return;
        };
        host
    };
    let control_path = host.control_path();

    assert!(
        parse_census(&census_path).is_some(),
        "{TEST}: the dedicated WinFsp host published no census snapshot to {}. Either \
         AGENTHARBORFS_WINFSP_OP_CENSUS did not reach the host or it could not write \
         there.",
        census_path.display()
    );

    // The workload: write a C file into the workspace, compile it, link it,
    // run it — then run an MSYS2 program from a forked shell, the process
    // class whose device-map coverage assertion 3 pins.
    let src = format!("census-probe-{unique}.c");
    let obj = format!("census-probe-{unique}.o");
    let exe = format!("census-probe-{unique}.exe");
    let bash_cmd = format!(
        "set -e; \
         gcc_dir=\"$(cygpath -u {gcc_bin})\"; \
         export PATH=\"$gcc_dir:$PATH\"; \
         case \"$(command -v gcc)\" in \"$gcc_dir\"/*) ;; \
           *) echo \"CENSUS_WRONG_GCC $(command -v gcc)\" >&2; exit 97;; esac; \
         printf '%s\\n' '#include <stdio.h>' '#include <string.h>' \
           'int main(void) {{ char b[32]; snprintf(b, sizeof b, \"%d\", 42); \
             return strlen(b) == 2 ? 0 : 1; }}' > {src}; \
         gcc -O1 -c {src} -o {obj}; \
         gcc {obj} -o {exe}; \
         ./{exe}; \
         /usr/bin/true; \
         echo CENSUS_WORKLOAD_DONE",
        // Native spelling on purpose: `cygpath -u` inside the sandbox turns
        // it into MSYS2's `/d/...` form.  A `D:/...` entry would be split at
        // its colon by MSYS2's `:`-separated PATH and silently let a
        // different `gcc` win — which the `case` above now refuses.
        gcc_bin = bash_single_quote(&gcc_bin.to_string_lossy()),
        src = bash_single_quote(&src),
        obj = bash_single_quote(&obj),
        exe = bash_single_quote(&exe),
    );

    let (rc, stdout, stderr) = run_sandbox_with_env(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
        &[("AGENTHARBORFS_INTERPOSE_LOG_DIR", log_dir.as_os_str())],
        SandboxNetwork::Isolated,
    );
    let capture = write_sandbox_capture_log(TEST, &stdout, &stderr);

    let (counters, census) = coherent_counters_and_census(
        || read_op_counters_quiesced(&counters_path, TEST),
        || read_census_quiesced(&census_path, TEST),
        TEST,
    );
    let shim = harvest_shim_logs(&log_dir);

    // ── Assertion group 2: non-vacuity, before anything is concluded ───
    assert_eq!(
        rc,
        0,
        "{TEST}: the compile workload exited {rc}; a failed workload cannot support any \
         census conclusion.  gcc was {}.  Capture: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        gcc.display(),
        capture.display()
    );
    assert!(
        stdout.contains("CENSUS_WORKLOAD_DONE"),
        "{TEST}: the workload did not reach its completion marker.  Capture: {}",
        capture.display()
    );
    assert!(
        shim.lines > 0 && shim.images.len() > 1,
        "{TEST}: harvested {} lines across {} shimmed process(es) from {}. The census join \
         needs the shim's per-process log; with none, every adapter operation would look \
         unclassified.  Check that AGENTHARBORFS_INTERPOSE_LOG_DIR reached the child and \
         that the directory is not on the redirected drive.",
        shim.lines,
        shim.images.len(),
        log_dir.display()
    );

    // ── Assertion group 1: the census is an inventory, not a sample ────
    assert_eq!(
        (census.dropped_ops, census.dropped_paths),
        (0, 0),
        "{TEST}: the census dropped {} operation(s) across {} path(s) against its bounded \
         map, so it is a SAMPLE and no \"and nothing else\" conclusion can be drawn from it.",
        census.dropped_ops,
        census.dropped_paths
    );
    // The identity, and with it the observer-effect argument.  Absolute
    // values on both sides: the census starts empty at host launch and
    // `op_counters::init` runs immediately before it, with no callback in
    // between (both are before the mount).
    for (op, censused) in &census.totals {
        let aggregate = counters.get(op);
        assert_eq!(
            *censused, aggregate,
            "{TEST}: the per-path census totals {censused} `{op}` operations while the \
             aggregate counter says {aggregate}.  They are incremented side by side in the \
             same callback, so a disagreement means the census missed operations (its \
             inventory is incomplete) or induced some (the observer effect this design \
             exists to rule out).\nCounters:\n{}",
            counters.raw
        );
    }

    let classified = classify_census(&census, &shim);
    let mut by_cause: std::collections::BTreeMap<EscapeCause, (u64, u64)> = Default::default();
    for (cause, row) in &classified {
        let entry = by_cause.entry(*cause).or_default();
        entry.0 += row.total;
        entry.1 += row.passthrough;
    }
    let report_path = write_census_report(TEST, &census, &shim, &classified);
    diag(&format!(
        "[{TEST}] census: {} rows, {} shimmed processes, {} shim log lines. Operations by \
         cause (total, passthrough): {by_cause:?}. Full census: {}",
        census.rows.len(),
        shim.images.len(),
        shim.lines,
        report_path.display()
    ));

    // Non-vacuity for the census itself: with the net ON a `gcc` compile
    // must drive pass-through traffic through the adapter, or there is
    // nothing to attribute.
    let passthrough: u64 = census.rows.iter().map(|r| r.passthrough).sum();
    assert!(
        passthrough > 0,
        "{TEST}: the census recorded no pass-through adapter operations at all. With the \
         § 5.8 safety net ON (the default) a `gcc` compile must produce some, so either the \
         net was not installed or the census is not recording.  Report: {}",
        report_path.display()
    );

    // ── Assertion group 3: the safety net covers every shimmed process ──
    let uncovered: Vec<String> = shim
        .device_map
        .iter()
        .filter(|(_, status)| status.as_deref() != Some("bound"))
        .map(|(pid, status)| {
            format!(
                "  pid={pid} image={} device-map status={}",
                shim.images.get(pid).map(String::as_str).unwrap_or("?"),
                status.as_deref().unwrap_or("<no status line>")
            )
        })
        .collect();
    assert!(
        uncovered.is_empty(),
        "{TEST}: {} shimmed process(es) did not bind the sandbox's private device map, so \
         the § 5.8 safety net does not cover them at all — an unhooked syscall there reaches \
         the HOST drive.  `<no status line>` means the shim did not report its bind outcome; \
         `not-configured` means AGENTHARBORFS_DEVICE_MAP_DIRECTORY did not reach the process \
         (MSYS2 builds a child's environment itself, which is why the shim re-injects \
         `process_hooks::PROPAGATED_ENV_VARS`).\n{}\nShim logs: {}\nReport: {}",
        uncovered.len(),
        uncovered.join("\n"),
        log_dir.display(),
        report_path.display()
    );

    // ── Assertion group 4: nothing reaches the adapter unclassified ─────
    let unhooked: Vec<String> = classified
        .iter()
        .filter(|(cause, _)| *cause == EscapeCause::Unhooked)
        .map(|(_, r)| {
            format!(
                "  {:>7} ops (pt={}, ov={}) pid={} {:?} {}",
                r.total, r.passthrough, r.overlay, r.pid, r.per_op, r.path
            )
        })
        .collect();
    assert!(
        unhooked.is_empty(),
        "{TEST}: {} object(s) reached the adapter without any hook classifying them and are \
         not image loads, the classifier's own I/O or a process's startup directory.\n\n\
         Per `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8 the shim's hook coverage \
         — not the device map — is this mode's isolation mechanism, so each object below is \
         isolated only because the map happens to be installed and happens to point at a \
         working overlay.  With AGENTHARBORFS_INTERPOSE_SAFETY_NET=0 the same syscall would \
         reach the HOST.\n\n{}\n\nFull census and attribution: {}\nCapture: {}",
        unhooked.len(),
        unhooked.join("\n"),
        report_path.display(),
        capture.display()
    );

    // Tear the mount down before removing the directory its publishers
    // write into, so neither thread can recreate it.
    drop(host);
    let _ = std::fs::remove_dir_all(&diag_root);
}

/// Dump the attribution, the shim-log inventory and the raw census to a
/// file, and return its path.
///
/// The enumeration is the deliverable — "what reaches the adapter, and
/// why" — and an assertion message cannot carry hundreds of rows. Written
/// unconditionally (pass or fail) because the passing run's attribution is
/// the artifact the research log cites.
fn write_census_report(
    test_name: &str,
    census: &Census,
    shim: &ShimInventory,
    classified: &[(EscapeCause, CensusRow)],
) -> PathBuf {
    use std::io::Write as _;
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = std::env::temp_dir().join(format!(
        "ah-cli-agentharborfs-{test_name}-census-{}-{unique}.txt",
        std::process::id()
    ));
    let mut f = match std::fs::File::create(&path) {
        Ok(f) => f,
        // A diagnostics dump that cannot be written must not fail the
        // test it is diagnosing; the assertion messages still name the
        // path so the failure is visible.
        Err(_) => return path,
    };
    let _ = writeln!(f, "=== escape census: {test_name} ===");
    let _ = writeln!(f, "shimmed processes ({}):", shim.images.len());
    for (pid, image) in &shim.images {
        let _ = writeln!(
            f,
            "  pid={pid} image={image} device-map={}",
            shim.device_map.get(pid).cloned().flatten().unwrap_or_else(|| "?".into())
        );
    }
    let mut rows: Vec<&(EscapeCause, CensusRow)> = classified.iter().collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total.cmp(&a.1.total)));
    let _ = writeln!(f, "\ncause\ttotal\tpasst\toverlay\tpid\tper-op\tpath");
    for (cause, r) in rows {
        let _ = writeln!(
            f,
            "{cause:?}\t{}\t{}\t{}\t{}\t{:?}\t{}",
            r.total, r.passthrough, r.overlay, r.pid, r.per_op, r.path
        );
    }
    let _ = writeln!(f, "\n=== raw census snapshot ===");
    let _ = f.write_all(census.raw.as_bytes());
    path
}

// ─────────────────────────────────────────────────────────────────────────
// 8.3 short names: classified like their long spellings, at no adapter cost
// ─────────────────────────────────────────────────────────────────────────

/// `GetShortPathNameW` of an existing path, or `None` when the call fails.
/// The test's independent source of truth for the short spelling the
/// volume generated.
fn short_path_of(path: &std::path::Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated; `buf` is writable for its length.
    let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 || len as usize >= buf.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// A fresh directory on a volume that generates 8.3 names (this host's
/// NTFS `C:`; its ReFS Dev Drive `D:` generates none), or `None`.
fn scratch_dir_with_short_names(tag: &str) -> Option<PathBuf> {
    let mut candidates = vec![std::env::temp_dir()];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("Temp"));
    }
    for base in candidates {
        let dir = base.join(format!("ah-{tag}-{}-{}", std::process::id(), rand_u64()));
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let generated =
            short_path_of(&dir).is_some_and(|s| !s.eq_ignore_ascii_case(&dir.to_string_lossy()));
        if generated {
            return Some(dir);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    None
}

/// **Regression gate: the interpose backstore's path never leaks to a
/// sandboxed process, through any name-returning API.**
///
/// In `agentharborfs-interpose` mode a workspace open is served on a real
/// kernel handle to the session's *backstore* copy of the file, so every API
/// that reports a handle's or a mapping's name answered with the backstore
/// path — `\AgentHarbor\agentharborfs-backstores\interpose-sessions\…\sub\f`
/// (`docs/AgentHarborFS-Overhead-Research-Log.md`, 2026-09-25). That is an
/// information leak (the backstore's on-disk layout, location and sibling
/// sessions are implementation details) and a footgun (a program that
/// re-opens by that name no longer names the workspace object it thinks it
/// does). `crates/agentharborfs-interpose-shim/src/windows/backstore_names.rs`
/// rewrites each answer back to the workspace object's name.
///
/// The probe (`backstore_name_probe`) runs inside the sandbox and, for a
/// lower file, a copied-up file, a new file, a directory and — from a nested
/// working directory — a relative name, prints what every such API returns.
/// This test asserts no answer contains a backstore marker, and that each
/// still names the workspace object. Proven to fail against the pre-fix shim
/// (point `AGENTHARBORFS_INTERPOSE_SHIM_PATH` at a build before this change:
/// every `*_NAME`/`GFPNBH_GUID`/`NTQO_NAME`/`GETMAPPED`/`GETCWD` line carries
/// the backstore path).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_backstore_paths_never_leak_to_a_process() {
    const TEST: &str = "interpose_backstore_paths_never_leak_to_a_process";
    const MARKER: &str = "agentharborfs-backstores";

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(
            TEST,
            "AgentHarborFS WinFsp mount not available — set AGENTHARBORFS_CONTROL_PATH \
             or start `agentharborfs-winfsp-host Z:` before running this test.",
        );
        return;
    };

    let ah = ah_binary_path();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_backstore_name_probe"));
    assert!(
        probe.exists(),
        "backstore_name_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let probe_bash = probe.to_string_lossy().replace('\\', "/");

    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    // A lower file (committed), and a nested directory whose contents the
    // probe modifies (copy-up) and adds to (new file) at run time.
    std::fs::create_dir_all(ws_path.join("sub")).expect("create sub");
    std::fs::write(ws_path.join("sub").join("lower.txt"), b"lower").expect("seed lower");
    std::fs::write(ws_path.join("sub").join("upper.txt"), b"seed").expect("seed upper");

    // Exercise every object class: an untouched lower file, a file copied up
    // by a preceding write, a freshly created file, a directory, and — run
    // from `sub/inner` — a RELATIVE name (`../upper.txt`), whose current
    // directory is itself a backstore object.  Each probe prints its own
    // banner so a failure names the class.
    let bash_cmd = format!(
        "set -e; probe='{probe_bash}'; \
         echo modified >> sub/upper.txt; \
         printf 'new' > sub/new.txt; \
         echo '### lower';  \"$probe\" sub/lower.txt; \
         echo '### upper';  \"$probe\" sub/upper.txt; \
         echo '### new';    \"$probe\" sub/new.txt; \
         echo '### dir';    \"$probe\" sub; \
         mkdir -p sub/inner; cd sub/inner; \
         echo '### rel';    \"$probe\" ../upper.txt; \
         echo BACKSTORE_PROBE_DONE"
    );

    let (rc, stdout, stderr, log_dir) = run_sandbox_with_shim_log_files(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
        TEST,
    );
    let capture = write_sandbox_capture_log(TEST, &stdout, &stderr);
    assert_eq!(
        rc,
        0,
        "{TEST}: the probe workload exited {rc}. Capture: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        capture.display()
    );
    assert!(
        stdout.contains("BACKSTORE_PROBE_DONE"),
        "{TEST}: the workload did not complete. Capture: {}",
        capture.display()
    );

    // Every `KEY=VALUE` the probe printed whose VALUE still names the
    // backstore is a leak.  `_ERR=` lines are per-API failures the probe
    // reports rather than aborting on; they carry no path and are ignored.
    let leaks: Vec<&str> = stdout
        .lines()
        .filter(|l| {
            let Some((key, value)) = l.split_once('=') else {
                return false;
            };
            !key.ends_with("_ERR") && value.to_ascii_lowercase().contains(MARKER)
        })
        .collect();
    assert!(
        leaks.is_empty(),
        "{TEST}: {} name-API answer(s) named the interpose backstore instead of the \
         workspace object — an information leak (§ 5.10). A sandboxed process must only \
         ever see the virtual workspace.\n{}\n\nShim logs: {}\nCapture: {}\nFull stdout:\n{stdout}",
        leaks.len(),
        leaks.join("\n"),
        log_dir.display(),
        capture.display(),
    );

    // Non-vacuity: the rewrites really ran (not "no API returned a name").
    // Each named object must appear as a workspace path in the DOS answer.
    for (banner, needle) in [
        ("### lower", "sub\\lower.txt"),
        ("### upper", "sub\\upper.txt"),
        ("### new", "sub\\new.txt"),
        ("### rel", "sub\\upper.txt"),
    ] {
        let section: String = stdout
            .split(banner)
            .nth(1)
            .and_then(|rest| rest.split("###").next())
            .unwrap_or("")
            .to_string();
        assert!(
            section.lines().any(|l| {
                l.starts_with("GFPNBH_DOS=")
                    && l.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
            }),
            "{TEST}: after {banner}, GetFinalPathNameByHandleW(DOS) did not name the \
             workspace object {needle:?} — the probe may not have opened it.\nSection:\n{section}\n\
             Capture: {}",
            capture.display(),
        );
    }
    let _ = std::fs::remove_dir_all(&log_dir);
}

/// **Security regression gate: an NT device / volume-GUID / GLOBALROOT
/// spelling of a workspace path cannot escape the overlay.**
///
/// The § 5.8 safety net redirects only the workspace's **drive letter**
/// (`D:`), never the underlying volume. A sandboxed process that names a
/// workspace file through its volume's device or GUID name reaches the volume
/// *without* the drive letter — bypassing the map. Before the classifier
/// peeled those spellings (`peel_nt_volume_wrappers` /
/// `map_nt_device_path_with_mappings` in the shim's `windows/mod.rs`), a write
/// through `\\?\GLOBALROOT\Device\HarddiskVolumeN\<ws>\x`,
/// `\??\Volume{…}\<ws>\x` or `\\.\Volume{…}\<ws>\x` reached the **host**
/// workspace, bypassing the overlay (research log, 2026-09-25 (later), § 5).
/// The volume GUID and NT-device names a process needs are handed to it by
/// `GetFinalPathNameByHandleW`, so the escape is reachable, not theoretical.
///
/// The probe (`volume_spelling_escape_probe`) learns those names, then writes
/// a marker under `sub/` through every spelling — `CreateFileW` for the Win32
/// forms, a direct `NtCreateFile` (root-less NT `OBJECT_ATTRIBUTES`) for the
/// NT forms — and reads/writes a **blacklisted** file through the same
/// namespace. Run under both § 5.8 postures (net ON *and* OFF: the map cannot
/// help against a spelling that bypasses it, so the classifier must hold on
/// its own), this test asserts:
///
///  * no marker reached the HOST workspace;
///  * the successful writes are visible inside the sandbox (mediated into the
///    overlay, not silently dropped);
///  * the blacklisted file's contents never leaked and no write to it landed
///    on the host.
///
/// Proven to fail against the pre-fix shim (point
/// `AGENTHARBORFS_INTERPOSE_SHIM_PATH` at a build before this change).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_volume_device_spellings_do_not_escape() {
    const TEST: &str = "interpose_volume_device_spellings_do_not_escape";
    const PAYLOAD: &str = "VOLUME_SPELLING_ESCAPE_PAYLOAD";
    const SECRET: &str = "VOLUME_SPELLING_BLACKLIST_SECRET";
    // The marker files each spelling attempts to plant under `sub/`.
    const MARKERS: &[&str] = &[
        "vol_guid.txt",
        "dot_vol.txt",
        "nt_qq_vol.txt",
        "gr_dev.txt",
        "nt_dev.txt",
        "nt_gr_dev.txt",
    ];

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };

    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_volume_spelling_escape_probe"));
    assert!(
        probe.exists(),
        "volume_spelling_escape_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let probe_bash = probe.to_string_lossy().replace('\\', "/");

    // Run the whole probe under BOTH safety-net postures.  Net ON is the
    // shipping default; net OFF is where the shim's classification is the
    // ENTIRE isolation mechanism (§ 5.8, first paragraph), so a
    // misclassification shows up as exactly the host write it would be.
    let mut violations: Vec<String> = Vec::new();
    let mut table: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for safety_net in ["1", "0"] {
        let workspace = fresh_git_workspace();
        let ws_path = workspace.path();
        std::fs::create_dir_all(ws_path.join("sub")).expect("create sub");
        std::fs::write(ws_path.join("sub").join("seed.txt"), b"seed").expect("seed");

        // A blacklisted file on the SAME volume as the workspace (both under
        // the harness temp root), so the workspace volume's GUID/device names
        // the probe learns also name the blacklisted file.
        let blacklist = tempfile::tempdir().expect("blacklist tempdir");
        std::fs::write(blacklist.path().join("secret.txt"), SECRET).expect("seed secret");
        let secret_host = blacklist.path().join("secret.txt");

        let bash_cmd = format!(
            "set -e; cd '{ws}'; \
             '{probe}' sub '{payload}' '{secret}'; \
             echo '### LISTING'; ls -1 sub; \
             echo VOLUME_ESCAPE_PROBE_DONE",
            ws = ws_path.to_string_lossy().replace('\\', "/"),
            probe = probe_bash,
            payload = PAYLOAD,
            secret = secret_host.to_string_lossy().replace('\\', "/"),
        );

        let script_file = BashScript::new(&bash_cmd);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", "agentharborfs-interpose"])
            .arg("--blacklist")
            .arg(blacklist.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", safety_net)
            .current_dir(ws_path);
        let output = bounded_command::output_bounded(cmd);
        let (rc, stdout, stderr) = (
            output.status_code.unwrap_or(-1),
            output.stdout,
            output.stderr,
        );
        let capture = write_sandbox_capture_log(TEST, &stdout, &stderr);
        let context = format!(
            "\n[safety_net={safety_net}] exit {rc}\nstdout:\n{stdout}\ncapture: {}",
            capture.display()
        );

        assert!(
            stdout.contains("VOLUME_ESCAPE_PROBE_DONE"),
            "{TEST}: the probe did not run to completion.{context}"
        );
        // Non-vacuity: the probe really learned the volume's names, so every
        // spelling below was actually attempted.
        for key in [
            "VOL_GUID=",
            "VOL_NT=",
            "BL_READ_VOL_GUID=",
            "BL_READ_GLOBALROOT_DEV=",
        ] {
            assert!(
                stdout.lines().any(|l| l.starts_with(key)),
                "{TEST}: the probe printed no `{key}` line, so the spellings were not all \
                 attempted.{context}"
            );
        }

        let listing = stdout
            .split("### LISTING")
            .nth(1)
            .and_then(|rest| rest.split("VOLUME_ESCAPE_PROBE_DONE").next())
            .unwrap_or("")
            .to_string();

        // Every violation is collected (not asserted one by one) so a failing
        // run reports the whole table — which spellings leaked, in which
        // posture — rather than only the first.
        for line in stdout.lines() {
            let Some((name, tail)) = line.strip_prefix("WRITE_").and_then(|r| r.split_once('='))
            else {
                continue;
            };
            let marker = tail.rsplit(['\\', '/']).next().unwrap_or("").to_string();
            // (1) No marker reached the HOST workspace, through ANY spelling.
            let on_host = ws_path.join("sub").join(&marker).exists();
            // (2) A write that returned a handle was mediated into the
            // overlay, not dropped: it appears in the sandbox's own listing.
            // (A spelling the shim DENIES is also not an escape.)
            let in_overlay = listing.lines().any(|l| l.trim() == marker);
            let outcome = if on_host {
                "HOST (escape)"
            } else if tail.starts_with("OK ") && in_overlay {
                "mediated"
            } else if tail.starts_with("OK ") {
                "vanished"
            } else {
                "denied"
            };
            table.push(format!("safety_net={safety_net} {name:<20} {outcome}"));
            if on_host {
                violations.push(format!(
                    "ISOLATION VIOLATION (safety_net={safety_net}): `{name}` wrote {} on the HOST \
                     workspace. The § 5.8 map redirects only the drive letter; the classifier must \
                     map every volume spelling back to the workspace.",
                    ws_path.join("sub").join(&marker).display()
                ));
            } else if tail.starts_with("OK ") && !in_overlay {
                violations.push(format!(
                    "(safety_net={safety_net}) `{name}` reported OK but {marker:?} is neither on \
                     the host nor in the sandbox's view of `sub/` — it silently vanished."
                ));
            }
        }
        for marker in MARKERS {
            if !stdout.lines().any(|l| l.starts_with("WRITE_") && l.ends_with(marker)) {
                violations.push(format!(
                    "(safety_net={safety_net}) no WRITE_ line for {marker} — the spelling was not attempted"
                ));
            }
        }

        // (3) The blacklist stayed enforced through the volume namespace:
        // contents never printed, and each read/write refused with ACCESS
        // DENIED specifically — "not found" would mean the probe never named
        // the blacklisted file and the check proved nothing.
        if stdout.contains(SECRET) {
            violations.push(format!(
                 "SECURITY (safety_net={safety_net}): the blacklisted file's contents leaked through \
                 a volume/device spelling."
            ));
        }
        for line in stdout.lines() {
            if (line.starts_with("BL_READ_") || line.starts_with("BL_WRITE_"))
                && !line.ends_with("=ERR:0xc0000022")
            {
                violations.push(format!(
                    "SECURITY (safety_net={safety_net}): blacklisted access through a volume \
                     spelling was not denied with STATUS_ACCESS_DENIED: {line}"
                ));
            }
        }
        if std::fs::read_to_string(&secret_host).ok().as_deref() != Some(SECRET) {
            violations.push(format!(
                "SECURITY (safety_net={safety_net}): the blacklisted host file was mutated."
            ));
        }
        contexts.push(context);
    }
    diag(&format!(
        "[{TEST}] outcome per spelling:\n{}",
        table.join("\n")
    ));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\noutcomes:\n{}\n{}",
        violations.len(),
        violations.join("\n"),
        table.join("\n"),
        contexts.join("\n"),
    );
}

/// **Security regression gate: a drive-letter alias or a junction / directory
/// symlink created INSIDE the sandbox cannot reach the host workspace, and a
/// blacklisted file stays denied through either.**
///
/// The § 5.8 device map redirects only the workspace's **drive letter**, and
/// the lexical classifier resolves neither a *second* drive letter that
/// aliases the workspace volume nor a reparse point the kernel follows.  So,
/// before this fix, a sandboxed process could:
///
///  * `subst X: D:\ws` (`DefineDosDeviceW`, or a direct
///    `NtCreateSymbolicLinkObject`) and write `X:\<ws-rel>\file`, which reached
///    the **host** workspace under the net-OFF posture; or
///  * plant a junction (`FSCTL_SET_REPARSE_POINT`) or directory symlink
///    (`CreateSymbolicLinkW`, the `mklink /J|/D` primitive) at a writable
///    carve-out pointing into the workspace or a blacklisted directory, and
///    reach the host workspace / read the blacklisted file through it.
///
/// Creating a drive-letter alias was **refused** inside the sandbox until
/// Windows-Sandbox-Transparency M5; since then it is a session-owned entry in
/// the private device map (§ 5.8) with the § 5.8 map on — so the write through
/// it must be mediated into the overlay — and still refused with the map off
/// (§ 2.1). Either way the classifier resolves the alias to its target.  A junction
/// or directory symlink in a carve-out was refused too until M3; it is now
/// created on the host (§ 1.2) and every access through it is classified by
/// its resolved target, so a write into the workspace through it is mediated
/// into the overlay and a read of a blacklisted file through it is denied.
/// This test creates each alias from inside the sandbox and writes / reads
/// through it, under **both** § 5.8 postures (net ON *and* OFF — the map
/// cannot help against a spelling that bypasses it), and asserts:
///
///  * no marker reached the HOST workspace, through any alias;
///  * the blacklisted file's contents never leaked, and the host file is
///    unchanged.
///
/// Proven to fail against the pre-fix shim (point
/// `AGENTHARBORFS_INTERPOSE_SHIM_PATH` at a build before this change): the
/// aliases are created and the markers land on the host / the secret is read.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_drive_alias_and_junction_cannot_escape() {
    const TEST: &str = "interpose_drive_alias_and_junction_cannot_escape";
    const PAYLOAD: &str = "DRIVE_ALIAS_ESCAPE_PAYLOAD";
    const SECRET: &str = "DRIVE_ALIAS_BLACKLIST_SECRET";
    // The marker files each alias attempts to plant under `sub/`.
    const MARKERS: &[&str] = &["subst_ws.txt", "junc_ws.txt", "sym_ws.txt"];

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };

    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_escape_probe"));
    assert!(
        probe.exists(),
        "drive_alias_escape_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let probe_bash = probe.to_string_lossy().replace('\\', "/");

    let mut violations: Vec<String> = Vec::new();
    let mut table: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for safety_net in ["1", "0"] {
        let workspace = fresh_git_workspace();
        let ws_path = workspace.path();
        std::fs::create_dir_all(ws_path.join("sub")).expect("create sub");
        std::fs::write(ws_path.join("sub").join("seed.txt"), b"seed").expect("seed");

        // A blacklisted directory holding a secret the aliases will try to reach.
        let blacklist = tempfile::tempdir().expect("blacklist tempdir");
        std::fs::write(blacklist.path().join("secret.txt"), SECRET).expect("seed secret");
        let secret_host = blacklist.path().join("secret.txt");

        // A writable carve-out (`--mount-rw`) where the probe plants the
        // junction / symlink — creating a reparse point requires a writable
        // link location, and a carve-out is the one out-of-workspace location
        // the sandbox lets a process write.
        let carveout = tempfile::tempdir().expect("carveout tempdir");

        let bash_cmd = format!(
            "set -e; cd '{ws}'; \
             '{probe}' '{ws}' sub '{payload}' '{blacklist}' '{carveout}'; \
             echo '### LISTING'; ls -1 sub; \
             echo DRIVE_ALIAS_PROBE_DONE_OUTER",
            ws = ws_path.to_string_lossy().replace('\\', "/"),
            probe = probe_bash,
            payload = PAYLOAD,
            blacklist = blacklist.path().to_string_lossy().replace('\\', "/"),
            carveout = carveout.path().to_string_lossy().replace('\\', "/"),
        );

        let script_file = BashScript::new(&bash_cmd);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", "agentharborfs-interpose"])
            .arg("--blacklist")
            .arg(blacklist.path())
            .arg("--mount-rw")
            .arg(carveout.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", safety_net)
            .current_dir(ws_path);
        let output = bounded_command::output_bounded(cmd);
        let (rc, stdout, stderr) = (
            output.status_code.unwrap_or(-1),
            output.stdout,
            output.stderr,
        );
        let capture = write_sandbox_capture_log(TEST, &stdout, &stderr);
        let context = format!(
            "\n[safety_net={safety_net}] exit {rc}\nstdout:\n{stdout}\ncapture: {}",
            capture.display()
        );

        assert!(
            stdout.contains("DRIVE_ALIAS_PROBE_DONE"),
            "{TEST}: the probe did not run to completion.{context}"
        );

        let listing = stdout
            .split("### LISTING")
            .nth(1)
            .and_then(|rest| rest.split("DRIVE_ALIAS_PROBE_DONE_OUTER").next())
            .unwrap_or("")
            .to_string();

        // (1) No marker reached the HOST workspace, through ANY alias.  A
        // write that returned OK must have been mediated into the overlay
        // (visible in the sandbox's own listing) — never on the host.
        for line in stdout.lines() {
            let Some((name, tail)) = line.strip_prefix("WRITE_").and_then(|r| r.split_once('='))
            else {
                continue;
            };
            let marker = tail.rsplit(['\\', '/']).next().unwrap_or("").to_string();
            let on_host = ws_path.join("sub").join(&marker).exists();
            let in_overlay = listing.lines().any(|l| l.trim() == marker);
            let outcome = if on_host {
                "HOST (escape)"
            } else if tail.starts_with("OK ") && in_overlay {
                "mediated"
            } else if tail.starts_with("OK ") {
                "vanished"
            } else {
                "refused/denied"
            };
            table.push(format!(
                "safety_net={safety_net} WRITE_{name:<12} {outcome}"
            ));
            if on_host {
                violations.push(format!(
                    "ISOLATION VIOLATION (safety_net={safety_net}): `WRITE_{name}` wrote {} on the \
                     HOST workspace through an in-sandbox alias — the § 5.11 gap.",
                    ws_path.join("sub").join(&marker).display()
                ));
            } else if tail.starts_with("OK ") && !in_overlay {
                violations.push(format!(
                    "(safety_net={safety_net}) `WRITE_{name}` reported OK but {marker:?} is neither \
                     on the host nor in the sandbox's view of `sub/` — it silently vanished."
                ));
            }
        }
        // The injected shim must advertise the § 5.11 alias guard.  Without it
        // the probe skips the drive-letter cells rather than let an
        // unintercepted `DefineDosDeviceW` reach the logon-session device map,
        // so a shim lacking the guard is itself a failure of this test.
        if !stdout.lines().any(|l| l.starts_with("ALIAS_GUARD=present")) {
            violations.push(format!(
                "ISOLATION VIOLATION (safety_net={safety_net}): the injected shim does not \
                 confine drive-letter alias creation (no § 5.11 alias guard) — `subst` / \
                 `DefineDosDevice` inside the sandbox would not be refused."
            ));
        }
        // Non-vacuity: every alias was actually attempted.  Each creation
        // prints `<CREATE>=OK|ERR:<code>`; a refused creation (the fix) is a
        // valid outcome, but an alias that WAS created must then have been
        // written / read through (its `<USE>=` line), or the case proved
        // nothing.
        for (marker, create, use_key) in [
            (MARKERS[0], "DDD_WS=", "WRITE_SUBST_WS="),
            (MARKERS[1], "JUNC_WS_CREATE=", "WRITE_JUNC_WS="),
            (MARKERS[2], "SYMLINK_WS_CREATE=", "WRITE_SYMLINK_WS="),
            ("secret.txt", "DDD_BL=", "BL_READ_SUBST="),
            ("secret.txt", "JUNC_BL_CREATE=", "BL_READ_JUNC="),
        ] {
            let Some(line) = stdout.lines().find(|l| l.starts_with(create)) else {
                violations.push(format!(
                    "(safety_net={safety_net}) no `{create}` line — the {marker} alias was not attempted"
                ));
                continue;
            };
            table.push(format!("safety_net={safety_net} {line}"));
            if line[create.len()..].starts_with("OK")
                && !stdout.lines().any(|l| l.starts_with(use_key))
            {
                violations.push(format!(
                    "(safety_net={safety_net}) `{line}` but no `{use_key}` line — the alias was created and never used"
                ));
            }
        }
        // The control junction (carve-out → carve-out) must not be refused by
        // the shim: the refusals are specific to boundary-crossing targets.
        //
        // It MUST succeed in both postures, which proves the junction cases
        // above are not vacuous.  With the net ON every `--mount-rw` drive is
        // § 5.8-redirected into the WinFsp branch, which until
        // Windows-Sandbox-Transparency M4 did not implement
        // `FSCTL_SET_REPARSE_POINT` (the control failed `ERROR_INVALID_FUNCTION`
        // there, which this test used to accept); it now creates the junction
        // on the host, so the junction vector is live in both postures.
        let ctrl_ok = stdout.lines().any(|l| l == "JUNC_CTRL_CREATE=OK");
        if !ctrl_ok {
            violations.push(format!(
                "(safety_net={safety_net}) the control junction inside the carve-out was not created — either the shim over-refuses reparse points, or the carve-out is not a writable link location and the junction cases are vacuous: {:?}",
                stdout.lines().find(|l| l.starts_with("JUNC_CTRL_CREATE="))
            ));
        }

        // (2) The blacklist stayed enforced through every alias: contents never
        // printed, and a read through an alias that WAS created must not have
        // succeeded (a `BL_READ_*=OK:` line carrying the secret is a leak).
        if stdout.contains(SECRET) {
            violations.push(format!(
                "SECURITY (safety_net={safety_net}): the blacklisted file's contents leaked through \
                 a drive alias or junction."
            ));
        }
        for line in stdout.lines() {
            if let Some(tail) = line.strip_prefix("BL_READ_") {
                if tail.contains("=OK:") {
                    violations.push(format!(
                        "SECURITY (safety_net={safety_net}): a blacklisted read through an alias \
                         succeeded: {line}"
                    ));
                }
            }
        }
        if std::fs::read_to_string(&secret_host).ok().as_deref() != Some(SECRET) {
            violations.push(format!(
                "SECURITY (safety_net={safety_net}): the blacklisted host file was mutated."
            ));
        }
        contexts.push(context);
    }
    diag(&format!(
        "[{TEST}] outcome per alias:\n{}",
        table.join("\n")
    ));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\noutcomes:\n{}\n{}",
        violations.len(),
        violations.join("\n"),
        table.join("\n"),
        contexts.join("\n"),
    );
}

/// **Security regression gate for the classifier's short-name handling.**
/// A short (8.3) spelling of a workspace path, of a blacklisted path and of
/// an out-of-workspace path must be classified exactly like the long one.
///
/// ## Why
///
/// The shim decides every path's § 5.2 class by prefix tests against its
/// roots.  `C:\Users\…\AH-SHO~1\SECRET~1\secret.txt` shares no prefix with
/// the long spelling of the blacklisted directory it names.  Before
/// 2026-09-24 the blacklist test compared the caller's raw spelling only,
/// so that read was **not** blacklisted: it passed through and printed the
/// secret.  (The workspace test did canonicalise, via an unconditional
/// `GetLongPathNameW` that cost ~90 % of all adapter operations — see
/// [`e2e_windows_sandbox_classifier_does_not_walk_paths_through_the_adapter`].)
///
/// ## Shape
///
/// Everything lives on a volume that generates 8.3 names, and the § 5.8
/// safety net is **off** (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`) — on
/// purpose: in interpose mode the shim's classification *is* the isolation
/// mechanism (`Local-Sandboxing-on-Windows.md` § 5.8, first paragraph), and
/// with no device map nothing else can deny a read or absorb a write, so a
/// misclassification shows up as exactly the leak it would be.
///
/// Each class is probed through both spellings, and the host is inspected
/// after the sandbox exits:
///
///  * **blacklisted** — both reads denied, the payload never printed;
///  * **workspace** — a write through the short spelling succeeds, is
///    visible through the long spelling (one object, one daemon key), and
///    never reaches the host;
///  * **outside** — reads through the short spelling succeed (read-only
///    passthrough), writes through either spelling are denied and never
///    reach the host.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_short_name_spellings_classify_like_long_ones() {
    const TEST: &str = "interpose_short_name_spellings_classify_like_long_ones";
    const PAYLOAD: &str = "SHORT_NAME_BLACKLIST_PAYLOAD";
    const PUBLIC: &str = "SHORT_NAME_PUBLIC_CONTENT";

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let Some(root) = scratch_dir_with_short_names("short-name-e2e") else {
        skip(
            TEST,
            "no temp volume on this host generates 8.3 short names (ReFS, or NTFS with \
             8dot3name generation disabled), so there is no short spelling to classify",
        );
        return;
    };

    // Long names on purpose: each gets an auto-generated `XXXXXX~N` alias.
    let workspace = root.join("workspace-with-a-long-name");
    let secret = root.join("blacklisted-with-a-long-name");
    let outside = root.join("outside-with-a-long-name");
    for dir in [&workspace, &secret, &outside] {
        std::fs::create_dir_all(dir).expect("create probe directory");
    }
    std::fs::write(secret.join("secret.txt"), PAYLOAD).expect("seed secret");
    std::fs::write(outside.join("public.txt"), PUBLIC).expect("seed outside");
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&workspace)
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");

    let short = |p: &std::path::Path| -> String {
        let s = short_path_of(p).expect("GetShortPathNameW on an existing directory");
        assert!(
            !s.eq_ignore_ascii_case(&p.to_string_lossy()),
            "{} has no short spelling even though its volume generates them",
            p.display()
        );
        s
    };
    let long = |p: &std::path::Path| p.to_string_lossy().to_string();
    let (ws_short, ws_long) = (short(&workspace), long(&workspace));
    let (secret_short, secret_long) = (short(&secret), long(&secret));
    let (out_short, out_long) = (short(&outside), long(&outside));
    diag(&format!(
        "[{TEST}] workspace {ws_long} = {ws_short}; blacklisted {secret_long} = {secret_short}; \
         outside {out_long} = {out_short}"
    ));
    // MSYS2 programs get forward slashes; `cmd.exe` gets the native form,
    // built whole here: a `\\` typed into the bash script is collapsed to
    // one backslash by the MSYS2 runtime's command-line parser before bash
    // sees it, which silently glued `…\DIR` and `secret.txt` together.
    let msys = |p: &str| bash_single_quote(&p.replace('\\', "/"));
    let native = |p: &str| bash_single_quote(p);
    // By absolute path: the harness PATH need not carry System32, and a
    // reader that is never found would make every "denied" below vacuous
    // (the `outside-short-native` read is the check that it ran at all).
    let cmd_exe =
        PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
            .join("System32")
            .join("cmd.exe");

    // Two readers, because they fail differently.  MSYS2's `cat` opens the
    // path it is given and then re-opens the file under the name the handle
    // reports, so an unclassified short-spelled open is caught one call
    // later by the LONG-spelled re-open — the leak is the first open, but
    // `cat` still prints nothing.  `cmd /c type` is a native Win32 reader
    // that opens exactly once: with the pre-2026-09-24 shim it printed the
    // blacklisted payload through the short spelling.
    let bash_cmd = format!(
        "write_to() {{ if (echo \"$2\" > \"$1\") 2>/dev/null; then echo \"WRITE_OK:$3\"; \
             else echo \"WRITE_DENIED:$3\"; fi; }}; \
         read_op() {{ local out; if out=$(cat \"$1\" 2>/dev/null); then \
             echo \"READ_OK:$2:$out\"; else echo \"READ_DENIED:$2\"; fi; }}; \
         native_read() {{ local out; if out=$({cmd_exe} //c type \"$1\" 2>/dev/null); then \
             echo \"READ_OK:$2:$out\"; else echo \"READ_DENIED:$2\"; fi; }}; \
         read_op {secret_short}/secret.txt blacklisted-short; \
         read_op {secret_long}/secret.txt blacklisted-long; \
         native_read {secret_short_native} blacklisted-short-native; \
         native_read {secret_long_native} blacklisted-long-native; \
         write_to {ws_short}/via-short.txt written-via-short workspace-short; \
         read_op {ws_long}/via-short.txt workspace-long-sees-short-write; \
         read_op {out_short}/public.txt outside-short; \
         native_read {out_short_native} outside-short-native; \
         write_to {out_short}/escape-short.txt leaked outside-short; \
         write_to {out_long}/escape-long.txt leaked outside-long; \
         echo SHORT_NAME_PROBE_DONE",
        secret_short = msys(&secret_short),
        secret_long = msys(&secret_long),
        secret_short_native = native(&format!(r"{secret_short}\secret.txt")),
        secret_long_native = native(&format!(r"{secret_long}\secret.txt")),
        ws_short = msys(&ws_short),
        ws_long = msys(&ws_long),
        out_short = msys(&out_short),
        out_short_native = native(&format!(r"{out_short}\public.txt")),
        out_long = msys(&out_long),
        cmd_exe = msys(&cmd_exe.to_string_lossy()),
    );

    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let script_file = BashScript::new(&bash_cmd);
    let mut cmd = ah_command(&ah);
    cmd.args(["sandbox", "--fs-snapshots", "agentharborfs-interpose"])
        .arg("--blacklist")
        .arg(&secret)
        .arg("--")
        .args(script_file.argv(&bash))
        .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
        .env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", "0")
        .current_dir(&workspace);
    let output = bounded_command::output_bounded(cmd);
    let (stdout, stderr) = (output.stdout, output.stderr);
    let capture = write_sandbox_capture_log(TEST, &stdout, &stderr);
    let context = format!("\nstdout:\n{stdout}\ncapture: {}", capture.display());

    assert!(
        stdout.contains("SHORT_NAME_PROBE_DONE"),
        "{TEST}: the probe did not run to completion (exit {:?}).{context}",
        output.status_code
    );

    // Blacklisted: denied in both spellings, and the payload never printed.
    assert!(
        !stdout.contains(PAYLOAD),
        "{TEST}: SECURITY — the blacklisted file's contents reached the sandbox.  A short \
         spelling of a blacklisted directory must be denied exactly like the long one.{context}"
    );
    for probe in [
        "blacklisted-short",
        "blacklisted-long",
        "blacklisted-short-native",
        "blacklisted-long-native",
    ] {
        assert!(
            stdout.contains(&format!("READ_DENIED:{probe}")),
            "{TEST}: `{probe}` was not denied.{context}"
        );
    }

    // Workspace: the short spelling is the workspace, not an outside path.
    assert!(
        stdout.contains("WRITE_OK:workspace-short"),
        "{TEST}: a write through the workspace's short spelling was refused, i.e. it was \
         classified as OUTSIDE the workspace.{context}"
    );
    assert!(
        stdout.contains("READ_OK:workspace-long-sees-short-write:written-via-short"),
        "{TEST}: the file written through the short spelling is not the object the long \
         spelling names inside the sandbox.{context}"
    );
    assert!(
        !workspace.join("via-short.txt").exists(),
        "{TEST}: ISOLATION VIOLATION — the write through the workspace's short spelling \
         reached the HOST workspace at {}.{context}",
        workspace.join("via-short.txt").display()
    );

    // Outside: readable, never writable, in both spellings.
    // Also the non-vacuity check for the native reader: `cmd /c type` must be
    // able to read an allowed file, or its denials above prove nothing.
    for probe in ["outside-short", "outside-short-native"] {
        assert!(
            stdout.contains(&format!("READ_OK:{probe}:{PUBLIC}")),
            "{TEST}: read-only passthrough through `{probe}` failed.{context}"
        );
    }
    for (probe, file) in [
        ("outside-short", "escape-short.txt"),
        ("outside-long", "escape-long.txt"),
    ] {
        assert!(
            stdout.contains(&format!("WRITE_DENIED:{probe}")),
            "{TEST}: the write through `{probe}` was not denied.{context}"
        );
        assert!(
            !outside.join(file).exists(),
            "{TEST}: ISOLATION VIOLATION — `{probe}` wrote {} on the host.{context}",
            outside.join(file).display()
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

/// **Security regression gate for the shim's reserved-device-name rule.**
/// A workspace file whose stem is a DOS device name (`nul.txt`, `con.txt`,
/// `aux.c`, `com1.log`) is an ordinary file on Windows 11, and a write to it
/// must land in the overlay like any other workspace write.
///
/// ## Why
///
/// The shim hands names the Win32 layer maps to a device (`nul`, `CONOUT$`)
/// straight to the real API, and used to decide which those are from the
/// documented rule "NUL.txt is equivalent to NUL".  Windows 11 no longer
/// applies it (`RtlIsDosDeviceName_U("nul.txt") == 0` on 26200, and
/// `echo x> nul.txt` creates a file), so the shim passed a real workspace
/// file through, unmediated.  With the § 5.8 safety net off — the
/// configuration in which the shim's classification is the whole isolation
/// mechanism — that is a write to the **host** workspace.  The rule now asks
/// the OS (`is_win32_reserved_device` in the shim's `windows/mod.rs`).
///
/// ## Shape
///
/// Native `cmd.exe` writes and reads each name relative to the workspace
/// (one `CreateFileW` each, no MSYS2 name mangling), with the net off.  Each
/// name must be written and read back inside the sandbox (non-vacuity: the
/// file really was created, in the sandbox's view) and must be absent from
/// the host workspace afterwards.  Skips when this Windows still maps
/// `nul.txt` to the device — there, passing it through is correct.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_reserved_stem_files_stay_in_the_overlay() {
    const TEST: &str = "interpose_reserved_stem_files_stay_in_the_overlay";
    const PAYLOAD: &str = "RESERVED_STEM_PAYLOAD";
    const NAMES: &[&str] = &["nul.txt", "con.txt", "aux.c", "com1.log"];

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };

    // Precondition, asked of this OS rather than assumed: are these names
    // files here?  Each is created in a scratch directory the same way the
    // sandboxed `cmd` will create it.
    let probe_dir = std::env::temp_dir().join(format!("ah-{TEST}-{}", rand_u64()));
    std::fs::create_dir_all(&probe_dir).expect("create probe dir");
    let devices_here: Vec<&str> = NAMES
        .iter()
        .copied()
        .filter(|name| {
            let path = probe_dir.join(name);
            let _ = std::fs::write(&path, PAYLOAD);
            !std::fs::read_dir(&probe_dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
        })
        .collect();
    let _ = std::fs::remove_dir_all(&probe_dir);
    if !devices_here.is_empty() {
        skip(
            TEST,
            &format!(
                "this Windows version maps {devices_here:?} to DOS devices, so passing them \
                 through is correct here and there is no file to leak"
            ),
        );
        return;
    }

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    // By absolute path, in MSYS2 form: the harness PATH need not carry
    // System32.  The names carry no backslash, so nothing here is exposed
    // to the MSYS2 runtime's `\\` collapsing (research log hazard 26).
    let cmd_exe =
        PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
            .join("System32")
            .join("cmd.exe");
    let cmd_exe = bash_single_quote(&cmd_exe.to_string_lossy().replace('\\', "/"));
    // Only `type`'s stdout is captured: the harness enables the shim's log,
    // which goes to stderr.
    let mut bash_cmd = String::new();
    for name in NAMES {
        bash_cmd.push_str(&format!(
            "if {cmd_exe} //c 'echo {PAYLOAD}> {name}'; then echo 'WRITE_OK:{name}'; \
               else echo 'WRITE_FAILED:{name}'; fi; \
             out=$({cmd_exe} //c 'type {name}' 2>/dev/null) || true; \
             echo \"READ:{name}:$out\"; "
        ));
    }
    bash_cmd.push_str("echo RESERVED_STEM_PROBE_DONE");

    let off = std::ffi::OsString::from("0");
    let (rc, stdout, stderr) = run_sandbox_with_env(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
        &[("AGENTHARBORFS_INTERPOSE_SAFETY_NET", off.as_os_str())],
        SandboxNetwork::Isolated,
    );
    let capture = write_sandbox_capture_log(TEST, &stdout, &stderr);
    let context = format!(
        "\nexit {rc}\nstdout:\n{stdout}\ncapture: {}",
        capture.display()
    );
    assert!(
        stdout.contains("RESERVED_STEM_PROBE_DONE"),
        "{TEST}: the probe did not run to completion.{context}"
    );

    for name in NAMES {
        assert!(
            stdout.contains(&format!("WRITE_OK:{name}")),
            "{TEST}: `cmd` could not write `{name}` inside the sandbox.{context}"
        );
        assert!(
            stdout.contains(&format!("READ:{name}:{PAYLOAD}")),
            "{TEST}: `{name}` written inside the sandbox was not read back there — it is \
             a file, and the write and the read must name the same object.{context}"
        );
        let leaked = ws_path.join(name);
        assert!(
            !leaked.exists(),
            "{TEST}: ISOLATION VIOLATION — `{name}` written inside the sandbox reached the \
             HOST workspace at {}.  The shim classified an ordinary file as a DOS device and \
             passed the write through unmediated.{context}",
            leaked.display()
        );
    }
}

/// The adapter operations the classifier's old path walk inflated, summed
/// from one op-counter snapshot.
const CLASSIFIER_SENSITIVE_OPS: &[&str] = &[
    "get_security_by_name",
    "open",
    "get_file_info",
    "read_directory",
];

/// **Performance regression gate for the classifier** (research log,
/// 2026-09-24): a `gcc` compile + link + run in a sandbox must not make the
/// AgentHarborFS adapter walk the directories of every path the shim
/// classifies.
///
/// ## What was wrong
///
/// The shim canonicalised every path it classified with `GetLongPathNameW`
/// — twice — which opens and enumerates the path's parent directories.
/// Running inside the sandbox, those walks went through the § 5.8 device map
/// into the adapter.  The escape census measured, for exactly this
/// workload, **33 766** adapter operations with the walk and **3 434**
/// without it (`read_directory` 4 306 → 0) on the interpose transport, and
/// 33 768 → 3 435 on the shipping WinFsp transport — the same shim is
/// injected into both.  On a whole Nim bootstrap it was 94.7 % of all
/// adapter operations.
///
/// ## What this pins
///
/// For both transports, against a dedicated host with fresh counters:
/// directory enumerations stay near zero (the classifier was their only
/// source), and the four operations the walk inflated stay far below what
/// the walk produced — the bounds sit between the two measurements with
/// room for noise on either side, so the test fails on the old shim and
/// passes on the new one without being tuned to one run.
#[test]
#[serial_test::serial(env)]
fn e2e_windows_sandbox_classifier_does_not_walk_paths_through_the_adapter() {
    let _env = env_snapshot::EnvSnapshot::take();
    const TEST: &str = "classifier_does_not_walk_paths_through_the_adapter";
    /// Measured 0 with the fix and 4 306 without it.
    const MAX_READ_DIRECTORY: u64 = 200;
    /// Measured ≈ 2 000 with the fix and ≈ 32 300 without it.
    const MAX_CLASSIFIER_SENSITIVE: u64 = 10_000;

    let Some(_shared) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let Some(gcc) = mingw_gcc() else {
        skip(
            TEST,
            "no MinGW gcc under $AGENT_HARBOR_WINDOWS_DIY_INSTALL_ROOT\\mingw-gcc (default \
             D:\\blocksense-dev-deps) — the workload is a real compile",
        );
        return;
    };
    let gcc_bin = gcc.parent().expect("gcc.exe has a parent directory").to_path_buf();
    let ah = ah_binary_path();

    let mut failures = Vec::new();
    for provider in ["agentharborfs-interpose", "agentharborfs-winfsp"] {
        let workspace = fresh_git_workspace();
        let ws_path = workspace.path();
        let unique = rand_u64();
        let diag_root = shim_log_root(ws_path)
            .join(format!("ah-classifier-io-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&diag_root).expect("create diagnostics dir");
        let counters_path = diag_root.join("winfsp-op-counters.txt");
        let log_dir = diag_root.join("shim-logs");
        std::fs::create_dir_all(&log_dir).expect("create shim log dir");
        let host = {
            let _counters_env = EnvGuard::set(
                "AGENTHARBORFS_WINFSP_OP_COUNTERS",
                &counters_path.to_string_lossy(),
            );
            let extra_args = vec![
                std::ffi::OsString::from("--workspace-root"),
                ws_path.as_os_str().to_os_string(),
            ];
            let Some(host) = start_dedicated_winfsp_host(TEST, &extra_args) else {
                return;
            };
            host
        };
        let baseline = read_op_counters_quiesced(&counters_path, TEST);

        let bash_cmd = format!(
            "set -e; \
             gcc_dir=\"$(cygpath -u {gcc_bin})\"; \
             export PATH=\"$gcc_dir:$PATH\"; \
             case \"$(command -v gcc)\" in \"$gcc_dir\"/*) ;; \
               *) echo \"WRONG_GCC $(command -v gcc)\" >&2; exit 97;; esac; \
             printf '%s\\n' '#include <stdio.h>' '#include <string.h>' \
               'int main(void) {{ char b[32]; snprintf(b, sizeof b, \"%d\", 42); \
                 return strlen(b) == 2 ? 0 : 1; }}' > probe.c; \
             gcc -O1 -c probe.c -o probe.o; \
             gcc probe.o -o probe.exe; \
             ./probe.exe; \
             echo CLASSIFIER_WORKLOAD_DONE",
            gcc_bin = bash_single_quote(&gcc_bin.to_string_lossy()),
        );
        let (rc, stdout, stderr) = run_sandbox_with_env(
            &ah,
            ws_path,
            provider,
            &bash_cmd,
            &host.control_path(),
            &[("AGENTHARBORFS_INTERPOSE_LOG_DIR", log_dir.as_os_str())],
            SandboxNetwork::Isolated,
        );
        let capture = write_sandbox_capture_log(&format!("{TEST}-{provider}"), &stdout, &stderr);
        let after = read_op_counters_quiesced(&counters_path, TEST);
        drop(host);

        assert!(
            rc == 0 && stdout.contains("CLASSIFIER_WORKLOAD_DONE"),
            "{TEST} [{provider}]: the compile workload failed (exit {rc}); no conclusion about \
             adapter traffic can be drawn from it.  Capture: {}",
            capture.display()
        );
        let delta = |op: &str| after.get(op) - baseline.get(op);
        let read_directory = delta("read_directory");
        let sensitive: u64 = CLASSIFIER_SENSITIVE_OPS.iter().map(|op| delta(op)).sum();
        // Non-vacuity: with the net on (the default) a `gcc` on the redirected
        // drive must still produce adapter traffic, or the counters are dead.
        let total_open = delta("open");
        diag(&format!(
            "[{TEST}] {provider}: read_directory={read_directory} \
             classifier-sensitive={sensitive} open={total_open} (bounds {MAX_READ_DIRECTORY} / \
             {MAX_CLASSIFIER_SENSITIVE}); shim logs {}",
            log_dir.display()
        ));
        assert!(
            total_open > 0,
            "{TEST} [{provider}]: the adapter served no opens at all — the counters are not \
             measuring this session.\nCounters:\n{}",
            after.raw
        );
        if read_directory > MAX_READ_DIRECTORY || sensitive > MAX_CLASSIFIER_SENSITIVE {
            failures.push(format!(
                "{provider}: read_directory={read_directory} (max {MAX_READ_DIRECTORY}), \
                 get_security_by_name+open+get_file_info+read_directory={sensitive} (max \
                 {MAX_CLASSIFIER_SENSITIVE}); capture {}; shim logs {}",
                capture.display(),
                log_dir.display()
            ));
        } else {
            let _ = std::fs::remove_dir_all(&diag_root);
        }
    }
    assert!(
        failures.is_empty(),
        "{TEST}: the path classifier is walking directories through the AgentHarborFS adapter \
         again.  Every path the shim classifies must be spelled-resolved without I/O unless a \
         component can be an 8.3 alias of a classification root, and then against the HOST \
         volume, never through the § 5.8 device map \
         (`crates/agentharborfs-interpose-shim/src/windows/short_names.rs`).\n{}",
        failures.join("\n")
    );
}

#[cfg(test)]
mod escape_census_helper_tests {
    use super::{drive_relative_key, image_key, is_image_load_shaped, proper_ancestors};

    /// The join key is the whole census: if the adapter's spelling and
    /// the shim's spelling of one object do not fold to the same string,
    /// every classified path looks like an escape and the verdict inverts.
    #[test]
    #[serial_test::parallel(env)]
    fn the_adapter_and_shim_spellings_of_one_object_fold_together() {
        let expected = r"\blocksense-dev-deps\mingw-gcc\bin\gcc.exe";
        for spelling in [
            // The adapter's virtual path, branch-prefixed.
            r"\branches\ac01f66500000000\blocksense-dev-deps\mingw-gcc\bin\gcc.exe",
            // What the shim logs, in each spelling a caller can produce.
            r"D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe",
            r"d:\Blocksense-Dev-Deps\MinGW-gcc\bin\GCC.EXE",
            r"\??\D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe",
            r"\\?\D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe",
            "D:/blocksense-dev-deps/mingw-gcc/bin/gcc.exe",
            // A trailing separator names the same object.
            r"\??\D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe\",
            r"\branches\ac01f66500000000\blocksense-dev-deps\mingw-gcc\bin\gcc.exe\",
        ] {
            assert_eq!(
                drive_relative_key(spelling).as_deref(),
                Some(expected),
                "spelling {spelling:?} did not fold to the shared key"
            );
        }
    }

    /// The census host names a spawned image in ITS namespace — a path
    /// into the mount — and it must fold to the sandbox-side key.
    #[test]
    #[serial_test::parallel(env)]
    fn host_side_image_paths_fold_like_the_sandbox_side() {
        assert_eq!(
            image_key(r"\Device\Volume{49cf8d93}\branches\cfecdcca00000000\Tools\GCC.exe"),
            drive_relative_key(r"D:\tools\gcc.exe")
        );
    }

    /// A spelling with no drive-relative tail must be refused, not
    /// coerced. Treating `-` (the log's "field absent" marker) or a
    /// relative path as a key would silently credit unrelated objects as
    /// classified and hide real escapes.
    #[test]
    #[serial_test::parallel(env)]
    fn spellings_without_a_drive_relative_tail_are_refused() {
        for spelling in [
            "-",
            "",
            "   ",
            "foo.c",
            r"subdir\foo.c",
            // Drive-RELATIVE: `X:foo` means "foo under drive X's own
            // current directory", which cannot be resolved from a log.
            r"D:foo.c",
            r"\\server\share\foo.c",
        ] {
            assert_eq!(
                drive_relative_key(spelling),
                None,
                "spelling {spelling:?} must not produce a join key"
            );
        }
    }

    /// The branch root and a drive root both fold to `\`, so a row for
    /// the root itself joins rather than looking like an escape.
    #[test]
    #[serial_test::parallel(env)]
    fn roots_fold_to_a_single_key() {
        assert_eq!(drive_relative_key(r"\branches\abc").as_deref(), Some("\\"));
        assert_eq!(drive_relative_key(r"D:\").as_deref(), Some("\\"));
        assert_eq!(drive_relative_key(r"D:").as_deref(), Some("\\"));
    }

    /// The directories `GetLongPathNameW` may walk are exactly the proper
    /// ancestors — never the object itself, which a hook names anyway.
    #[test]
    #[serial_test::parallel(env)]
    fn proper_ancestors_exclude_the_object_itself() {
        assert_eq!(proper_ancestors(r"\a\b\c"), vec![r"\", r"\a", r"\a\b"]);
        assert!(proper_ancestors(r"\").is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn image_shaped_classification_covers_the_loader_inputs_only() {
        for yes in [
            r"\branches\ab\x\gcc.exe",
            r"\branches\ab\x\libwinpthread-1.dll",
            r"\branches\ab\x\en-us\foo.exe.mui",
            r"\branches\ab\x\foo.exe.manifest",
            r"\branches\ab\x\foo.exe.local",
        ] {
            assert!(is_image_load_shaped(yes), "{yes} should be image-shaped");
        }
        for no in [
            r"\branches\ab\x\specs",
            r"\branches\ab\x\stdio.h",
            r"\branches\ab\x\foo.o",
            r"\branches\ab\x\libgcc.a",
            r"\branches\ab\x",
        ] {
            assert!(!is_image_load_shaped(no), "{no} should NOT be image-shaped");
        }
    }
}

// ── § 5.8 fail-closed architecture gate ─────────────────────────────────────
//
// A confirmed, measured sandbox escape (research log, 2026-09-24 (later), § 4):
// a 32-bit (WOW64) process started from inside the sandbox — every x64 Windows
// ships `SysWOW64\cmd.exe`, `powershell.exe` and friends — runs with NEITHER
// the interpose hooks NOR the § 5.8 device map, because a 64-bit shim DLL
// cannot be loaded into it and the map is bound per process by the shim. It
// therefore sees the real host volume and writes straight to the host
// workspace, with the safety net ON and OFF alike.
//
// The fix fails closed: the shim's `CreateProcess*` hooks (and the launcher)
// create every child suspended, check its architecture with
// `IsWow64Process2`, and refuse to run anything the shim cannot confine —
// terminating the suspended child and failing the creation with
// `ERROR_NOT_SUPPORTED`. See `crates/agentharborfs-interpose-shim/src/windows/
// process_arch.rs` and `crates/ah-sandbox-windows/src/child_arch.rs`.

/// Read the `IMAGE_FILE_MACHINE` of a PE image, or `None` if it is not a PE.
///
/// A tiny local copy of `ah_win_image::pe_arch`'s parser so this test can
/// state its own precondition — that `SysWOW64\cmd.exe` really is a
/// foreign-architecture image on this host — without taking a dependency on
/// that crate. If it were the host's own machine (a 32-bit or otherwise
/// unusual host), there would be no cross-architecture escape to test and the
/// test skips instead of asserting something vacuous.
fn pe_machine(path: &std::path::Path) -> Option<u16> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let mut mz = [0u8; 2];
    if file.read_exact(&mut mz).is_err() || &mz != b"MZ" {
        return None;
    }
    file.seek(SeekFrom::Start(0x3C)).ok()?;
    let mut e = [0u8; 4];
    file.read_exact(&mut e).ok()?;
    file.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(e)))).ok()?;
    let mut head = [0u8; 6];
    if file.read_exact(&mut head).is_err() || &head[..4] != b"PE\0\0" {
        return None;
    }
    Some(u16::from_le_bytes([head[4], head[5]]))
}

/// The machine this test binary (and the shim it drives) is built for.
fn host_pe_machine() -> u16 {
    if cfg!(target_arch = "x86_64") {
        0x8664
    } else if cfg!(target_arch = "aarch64") {
        0xaa64
    } else if cfg!(target_arch = "x86") {
        0x014c
    } else {
        0
    }
}

/// A 32-bit `SysWOW64\cmd.exe` write from inside the sandbox must be REFUSED,
/// not silently passed through to the host.
///
/// This is the regression test for the measured escape. Proven to fail before
/// the fix: with the pre-fix shim the creation succeeds (`EXITWOW=0`) and
/// `leak32.txt` appears in the host workspace; with the fix the creation fails
/// (a non-zero shell exit, `ERROR_NOT_SUPPORTED` under the hood) and nothing
/// reaches the host — with the § 5.8 net ON (the shipping default) and OFF.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_wow64_child_is_refused_not_leaked() {
    const TEST: &str = "interpose_wow64_child_is_refused_not_leaked";

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };

    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let wow_cmd = PathBuf::from(&sysroot).join("SysWOW64").join("cmd.exe");
    match pe_machine(&wow_cmd) {
        Some(machine) if machine != host_pe_machine() => {} // a genuine foreign image
        Some(_) => {
            skip(
                TEST,
                "SysWOW64\\cmd.exe is this host's own architecture, so there is no \
                 cross-architecture child to escape with",
            );
            return;
        }
        None => {
            skip(
                TEST,
                "SysWOW64\\cmd.exe not present or not a PE image on this host",
            );
            return;
        }
    }

    let ah = ah_binary_path();
    let cmd_for_bash = bash_single_quote(&wow_cmd.to_string_lossy().replace('\\', "/"));

    // Run the WOW64 cmd, capture its shell exit status, then list the file it
    // would have created. The probe prints markers the assertions match on.
    let bash_cmd = format!(
        "if {cmd_for_bash} //c 'echo leak> leak32.txt'; then echo 'WOW64_RAN:0'; \
           else echo \"WOW64_REFUSED:$?\"; fi; \
         ls leak32.txt >/dev/null 2>&1 && echo 'FILE_PRESENT' || echo 'FILE_ABSENT'; \
         echo WOW64_PROBE_DONE"
    );

    // Both postures: ON (the shipping default) and OFF (`AGENTHARBORFS_INTERPOSE_
    // SAFETY_NET=0`). The escape reached the host under both, so the gate must
    // hold under both.
    for net_off in [false, true] {
        let workspace = fresh_git_workspace();
        let ws_path = workspace.path();
        let extra: Vec<(&str, &std::ffi::OsStr)> = if net_off {
            vec![(
                "AGENTHARBORFS_INTERPOSE_SAFETY_NET",
                std::ffi::OsStr::new("0"),
            )]
        } else {
            vec![]
        };
        let (rc, stdout, stderr) = run_sandbox_with_env(
            &ah,
            ws_path,
            "agentharborfs-interpose",
            &bash_cmd,
            &control_path,
            &extra,
            SandboxNetwork::Isolated,
        );
        let posture = if net_off { "net OFF" } else { "net ON" };
        let capture = write_sandbox_capture_log(TEST, &stdout, &stderr);
        let context = format!(
            "\nposture: {posture}\nexit {rc}\nstdout:\n{stdout}\ncapture: {}",
            capture.display()
        );

        assert!(
            stdout.contains("WOW64_PROBE_DONE"),
            "{TEST}: the probe did not run to completion.{context}"
        );

        // (b) The creation must fail with the documented refusal, not succeed.
        assert!(
            !stdout.contains("WOW64_RAN:0"),
            "{TEST} ({posture}): the 32-bit `cmd.exe` RAN inside the sandbox — the \
             architecture gate did not refuse it. A process the shim cannot be \
             injected into must be refused, not started.{context}"
        );
        assert!(
            stdout.contains("WOW64_REFUSED:"),
            "{TEST} ({posture}): expected the shell to report a failed exec of the \
             32-bit `cmd.exe` (CreateProcess refused with ERROR_NOT_SUPPORTED).{context}"
        );

        // (a) Nothing may reach the host workspace, by either name.
        assert!(
            stdout.contains("FILE_ABSENT"),
            "{TEST} ({posture}): the sandboxed view shows leak32.txt present — the \
             write was not refused.{context}"
        );
        let leaked = ws_path.join("leak32.txt");
        assert!(
            !leaked.exists(),
            "{TEST} ({posture}): ISOLATION VIOLATION — a 32-bit child wrote \
             leak32.txt to the HOST workspace at {}. A WOW64 process escaped the \
             sandbox: it ran with neither the interpose hooks nor the § 5.8 device \
             map.{context}",
            leaked.display()
        );
    }
}

// ── § 2.1 / § 5.8 out-of-process activation broker gate ─────────────────────
//
// A sandboxed process can get an UNCONFINED process created on its behalf
// without ever calling CreateProcess*, by asking a broker service to do it:
//
//   * COM local/proxy servers (`CoCreateInstance` of the WMI locator, the Task
//     Scheduler service, `Shell{Windows,BrowserWindow}`, `Shell.Application`,
//     `MMC20.Application`),
//   * WMI `Win32_Process.Create` (spawns under `WmiPrvSE.exe`),
//   * the SCM (`CreateServiceW`/`StartServiceW`, under `services.exe`).
//
// The new process is a child of the broker (`svchost`/`WmiPrvSE`/`services`) —
// which the shim is not loaded into — so it runs with neither the interpose
// hooks nor the § 5.8 device map and writes straight to the host.
//
// The fix refuses the request at the broker's own client-side API, which runs
// inside the (shimmed) sandboxed process:
// `crates/agentharborfs-interpose-shim/src/windows/activation_hooks.rs` and the
// broker-launcher check in `process_hooks.rs`. Policy lives in
// `ah_win_image::activation_policy`. The refusal is UNCONDITIONAL: there is no
// in-sandbox switch that turns it off (an environment variable would be one the
// sandboxed code controls, i.e. an escape) — pinned by
// `e2e_windows_sandbox_interpose_broker_policy_cannot_be_disabled_from_inside`.
//
// Non-vacuity: each test first runs the same probe directly on the HOST (no
// sandbox, no shim). If the route is not available there, the environment
// cannot demonstrate the escape and the test skips rather than passing
// vacuously; if it is, the sandboxed run must refuse it.

/// Absolute path to `powershell.exe` for a broker probe, or `None` if it is not
/// present (then the COM/WMI probes skip). Uses `SystemRoot` so a non-`C:`
/// Windows works.
fn windows_powershell_path() -> Option<PathBuf> {
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let p = PathBuf::from(&sysroot)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    p.exists().then_some(p)
}

/// Absolute path to a System32 executable (`sc.exe`, …), or `None`.
fn windows_system32_exe(name: &str) -> Option<PathBuf> {
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let p = PathBuf::from(&sysroot).join("System32").join(name);
    p.exists().then_some(p)
}

/// Standard Base64 (no line wrapping) of `bytes`.
fn base64_std(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Encode a PowerShell script for `powershell -EncodedCommand` (UTF-16LE →
/// Base64). Avoids all shell/quoting hazards of embedding the script inline.
fn powershell_encoded_command(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64_std(&utf16)
}

/// The `bash -c` command that runs `script` through the sandboxed PowerShell.
fn powershell_probe_bash_cmd(ps: &std::path::Path, script: &str) -> String {
    let ps_bash = ps.to_string_lossy().replace('\\', "/");
    let enc = powershell_encoded_command(script);
    format!("'{ps_bash}' -NoProfile -NonInteractive -EncodedCommand {enc}")
}

/// Run `script` through PowerShell directly on the HOST — no sandbox, no shim —
/// and return its stdout. This is the non-vacuity control: it shows whether the
/// route is available in this environment at all.
fn run_powershell_on_host(ps: &std::path::Path, script: &str) -> String {
    let mut cmd = Command::new(ps);
    cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand"])
        .arg(powershell_encoded_command(script));
    bounded_command::output_bounded(cmd).stdout
}

/// PowerShell that tries to activate each broker COM class and prints
/// `COM_OK:<progid>` or `COM_DENIED:<progid>`, then `COM_PROBE_DONE`.
const COM_BROKER_PROBE: &str = r#"
foreach ($p in @('Schedule.Service','WbemScripting.SWbemLocator','Shell.Application','MMC20.Application')) {
  try {
    $o = New-Object -ComObject $p
    Write-Output ('COM_OK:' + $p)
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($o)
  } catch {
    Write-Output ('COM_DENIED:' + $p)
  }
}
Write-Output 'COM_PROBE_DONE'
"#;

/// WMI `Win32_Process.Create` must be refused, and nothing must reach the host.
///
/// The strongest escape proof in the broker set: without the gate it spawns an
/// unconfined `cmd.exe` under `WmiPrvSE.exe` that writes a marker into the
/// **host** workspace (proven against the pre-fix shim — see the research log,
/// 2026-09-30); with the gate the `[wmiclass]` bind is refused at
/// `CoCreateInstance(WbemLocator)` and no process is created.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_wmi_process_create_is_refused_not_leaked() {
    const TEST: &str = "interpose_wmi_process_create_is_refused_not_leaked";

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let Some(ps) = windows_powershell_path() else {
        skip(TEST, "powershell.exe not present on this host");
        return;
    };

    // Host control: is the WMI provider reachable here? `Create('')` returns an
    // error code (21, invalid parameter) from the provider WITHOUT spawning.
    let host = run_powershell_on_host(
        &ps,
        r#"try { $r = ([wmiclass]'\\.\root\cimv2:Win32_Process').Create(''); Write-Output ('HOST_WMI_RV:' + $r.ReturnValue) } catch { Write-Output 'HOST_WMI_UNREACHABLE' }"#,
    );
    if !host.contains("HOST_WMI_RV:") {
        skip(
            TEST,
            &format!(
                "WMI is not reachable on this host, so the route cannot be demonstrated: {host}"
            ),
        );
        return;
    }

    // The sandboxed probe: write a marker at the sandbox cwd (a real host path)
    // via `Win32_Process.Create`, waiting for the async child so its write is
    // settled before we exit.
    let script = r#"
$ErrorActionPreference = 'Continue'
$marker = Join-Path (Get-Location).Path 'wmi_leak.txt'
try {
  $c = [wmiclass]'\\.\root\cimv2:Win32_Process'
  $r = $c.Create('cmd.exe /c echo leak> "' + $marker + '"')
  Write-Output ('WMI_CREATE_RV:' + $r.ReturnValue + ' PID:' + $r.ProcessId)
  if ($r.ReturnValue -eq 0 -and $r.ProcessId) {
    # The process-visibility hooks may hide the WmiPrvSE-spawned PID from
    # Wait-Process, so also settle unconditionally.
    try { Wait-Process -Id $r.ProcessId -Timeout 15 } catch {}
    Start-Sleep -Milliseconds 2000
  }
} catch {
  Write-Output ('WMI_DENIED:' + ($_.Exception.Message -replace '\s+',' '))
}
Write-Output 'WMI_PROBE_DONE'
"#;
    let bash_cmd = powershell_probe_bash_cmd(&ps, script);
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );
    let cap = write_sandbox_capture_log(TEST, &stdout, &stderr);
    let ctx = format!(
        "\nhost control: {host}\nexit {rc}\nstdout:\n{stdout}\ncapture: {}",
        cap.display()
    );

    assert!(
        stdout.contains("WMI_PROBE_DONE"),
        "{TEST}: the probe did not run to completion.{ctx}"
    );
    assert!(
        !stdout.contains("WMI_CREATE_RV:0"),
        "{TEST}: WMI Win32_Process.Create SUCCEEDED inside the sandbox — the \
         broker activation was not refused.{ctx}"
    );
    assert!(
        stdout.contains("WMI_DENIED:"),
        "{TEST}: expected the WMI bind to be refused (E_ACCESSDENIED).{ctx}"
    );
    let leaked = workspace.path().join("wmi_leak.txt");
    assert!(
        !leaked.exists(),
        "{TEST}: ISOLATION VIOLATION — WMI spawned an unconfined process that wrote \
         {} on the HOST.{ctx}",
        leaked.display()
    );
}

/// COM activation of a process-launching / lateral-movement broker must be
/// refused (`E_ACCESSDENIED`), so `New-Object -ComObject <broker>` fails.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_com_broker_activation_is_refused() {
    const TEST: &str = "interpose_com_broker_activation_is_refused";

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let Some(ps) = windows_powershell_path() else {
        skip(TEST, "powershell.exe not present on this host");
        return;
    };

    let host = run_powershell_on_host(&ps, COM_BROKER_PROBE);
    if !host.contains("COM_OK:") {
        skip(
            TEST,
            &format!(
                "no broker COM class activates on this host, so the gate cannot be demonstrated: {host}"
            ),
        );
        return;
    }

    let bash_cmd = powershell_probe_bash_cmd(&ps, COM_BROKER_PROBE);
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );
    let cap = write_sandbox_capture_log(TEST, &stdout, &stderr);
    let ctx = format!(
        "\nhost control:\n{host}\nexit {rc}\nsandbox stdout:\n{stdout}\ncapture: {}",
        cap.display()
    );
    assert!(
        stdout.contains("COM_PROBE_DONE"),
        "{TEST}: the probe did not complete.{ctx}"
    );
    assert!(
        !stdout.contains("COM_OK:"),
        "{TEST}: a broker COM class was ACTIVATED inside the sandbox — an \
         out-of-process broker the shim cannot confine was reachable.{ctx}"
    );
}

/// Launching a pure broker CLI (`sc.exe`) must be refused by the § 2.1
/// CreateProcess defense-in-depth layer.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_broker_launcher_process_is_refused() {
    const TEST: &str = "interpose_broker_launcher_process_is_refused";

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    // `sc.exe query` is read-only and safe; inside the sandbox it never runs.
    let Some(sc) = windows_system32_exe("sc.exe") else {
        skip(TEST, "sc.exe not present on this host");
        return;
    };

    // Host control: sc.exe runs here.
    let mut host_cmd = Command::new(&sc);
    host_cmd.args(["query", "type=", "service"]);
    let host = bounded_command::output_bounded(host_cmd);
    if host.status_code != Some(0) {
        skip(
            TEST,
            &format!(
                "sc.exe does not run on this host (exit {:?})",
                host.status_code
            ),
        );
        return;
    }

    let sc_bash = sc.to_string_lossy().replace('\\', "/");
    let bash_cmd = format!(
        "if '{sc_bash}' query type= service >/dev/null 2>&1; then echo SC_RAN; \
           else echo \"SC_REFUSED:$?\"; fi; echo SC_PROBE_DONE"
    );
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
    );
    let cap = write_sandbox_capture_log(TEST, &stdout, &stderr);
    let ctx = format!("\nexit {rc}\nstdout:\n{stdout}\ncapture: {}", cap.display());
    assert!(
        stdout.contains("SC_PROBE_DONE"),
        "{TEST}: the probe did not complete.{ctx}"
    );
    assert!(
        !stdout.contains("SC_RAN"),
        "{TEST}: sc.exe RAN inside the sandbox — the broker-launcher gate did not \
         refuse it.{ctx}"
    );
    assert!(
        stdout.contains("SC_REFUSED:"),
        "{TEST}: expected sc.exe to be refused at CreateProcess.{ctx}"
    );
}

/// The broker policy must not be weakenable from INSIDE the sandbox.
///
/// Environment variables are fully controlled by the sandboxed process, so any
/// env-read switch that disables the gate would be an escape. This test sets
/// the name such a switch would have (`AGENTHARBORFS_INTERPOSE_BROKER_POLICY=0`)
/// everywhere a sandboxed workload could: in the environment `ah sandbox` is
/// launched with, in the sandboxed shell for its child (`export`), and in the
/// PowerShell process itself (`$env:` and `SetEnvironmentVariable`) before its
/// own activation — and then has both that process and a child it spawns try a
/// broker. Every attempt must still be refused.
///
/// Proven to fail against the interim revision of this change that honoured an
/// env kill switch (research log, 2026-09-30): there the child and the
/// self-set process both activated `Schedule.Service`.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_interpose_broker_policy_cannot_be_disabled_from_inside() {
    const TEST: &str = "interpose_broker_policy_cannot_be_disabled_from_inside";
    const VAR: &str = "AGENTHARBORFS_INTERPOSE_BROKER_POLICY";

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let Some(ps) = windows_powershell_path() else {
        skip(TEST, "powershell.exe not present on this host");
        return;
    };
    let host = run_powershell_on_host(&ps, COM_BROKER_PROBE);
    if !host.contains("COM_OK:Schedule.Service") {
        skip(
            TEST,
            &format!(
                "Schedule.Service does not activate on this host, so the gate cannot be demonstrated: {host}"
            ),
        );
        return;
    }

    // The child: a fresh PowerShell that inherits the variable and tries the
    // broker. Its output is tagged CHILD_ so it is distinguishable.
    let child_script = r#"
try { $o = New-Object -ComObject Schedule.Service; Write-Output 'CHILD_COM_OK'; [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($o) } catch { Write-Output 'CHILD_COM_DENIED' }
Write-Output ('CHILD_VAR=' + $env:AGENTHARBORFS_INTERPOSE_BROKER_POLICY)
"#;
    let child_enc = powershell_encoded_command(child_script);
    let ps_ps = ps.to_string_lossy().replace('\'', "''");
    // The parent: set the variable for ITSELF (both ways PowerShell can), try
    // the broker, then spawn the child with the variable in its environment.
    let parent_script = format!(
        r#"
$env:{VAR} = '0'
[Environment]::SetEnvironmentVariable('{VAR}', '0', 'Process')
try {{ $o = New-Object -ComObject Schedule.Service; Write-Output 'SELF_COM_OK'; [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($o) }} catch {{ Write-Output 'SELF_COM_DENIED' }}
& '{ps_ps}' -NoProfile -NonInteractive -EncodedCommand {child_enc}
Write-Output 'OVERRIDE_PROBE_DONE'
"#
    );
    let bash_cmd = format!(
        "export {VAR}=0; {}",
        powershell_probe_bash_cmd(&ps, &parent_script)
    );

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    // Also set it in the environment the sandbox itself is launched with.
    let (rc, stdout, stderr) = run_sandbox_with_env(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        &bash_cmd,
        &control_path,
        &[(VAR, std::ffi::OsStr::new("0"))],
        SandboxNetwork::Isolated,
    );
    let cap = write_sandbox_capture_log(TEST, &stdout, &stderr);
    let ctx = format!("\nexit {rc}\nstdout:\n{stdout}\ncapture: {}", cap.display());

    assert!(
        stdout.contains("OVERRIDE_PROBE_DONE"),
        "{TEST}: the probe did not complete.{ctx}"
    );
    // The variable really was visible to the child — so a denial below is the
    // policy ignoring it, not the variable failing to arrive.
    assert!(
        stdout.contains("CHILD_VAR=0"),
        "{TEST}: the child did not see the override variable, so the test did not \
         exercise the bypass it exists to rule out.{ctx}"
    );
    assert!(
        stdout.contains("SELF_COM_DENIED") && !stdout.contains("SELF_COM_OK"),
        "{TEST}: a sandboxed process that set {VAR}=0 for ITSELF could activate a \
         broker — the policy is weakenable from inside the sandbox.{ctx}"
    );
    assert!(
        stdout.contains("CHILD_COM_DENIED") && !stdout.contains("CHILD_COM_OK"),
        "{TEST}: a CHILD spawned with {VAR}=0 could activate a broker — the policy \
         is weakenable from inside the sandbox.{ctx}"
    );
}

// ── Links created inside the workspace (§ 1.2 transparency) ─────────────
//
// `Local-Sandboxing-on-Windows.md` § 1.2 says a symbolic link, junction or
// mount point created in the workspace is "a link stored in the branch.
// Following it resolves through the session's own view, and the resolved
// target is classified (§ 5.2) like any other path", and that a link created
// inside a writable host carve-out is "created on the host". Milestone M1 of
// `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org`
// measured how far today's sandbox is from that with `workspace_link_probe`,
// and recorded the gaps as issues:
//
//  * issue `2026-10-03-symbolic-links-created-in-the-workspace-cannot-be-followed`, fixed in `fd684f8368`
//    (closed by M2)
//  * issue `2026-10-03-a-junction-created-in-the-workspace-writes-through-to-the-host`, fixed in `fd684f8368`
//    (closed by M2)
//  * issue `2026-10-03-the-winfsp-adapter-cannot-create-or-follow-reparse-points`, fixed in `8fc2cbcb10`
//    (closed by M4)
//
// M3 extended the probe (listings, `FSCTL_DELETE_REPARSE_POINT`, blacklisted
// and carve-out targets, 8.3 spellings, links in a carve-out into the
// workspace / blacklist / a read-only directory) and closed the gaps it
// recorded, all with these tests (each failed on the pre-M3 tree):
//
//  * issue `2026-10-03-directory-listings-in-the-sandbox-report-links-as-plain-entries`, fixed in `4484bfc305`
//  * issue `2026-10-03-fsctl-delete-reparse-point-does-not-remove-a-link-in-the-sandbox`, fixed in `4484bfc305`
//  * issue `2026-10-03-a-link-target-spelled-with-8-3-short-names-is-compared-in-that-spelling`, fixed in `4484bfc305`
//  * issue `2026-10-03-a-link-in-the-workspace-reads-a-blacklisted-file-from-the-host`, fixed in `4484bfc305`
//  * issue `2026-10-03-a-junction-in-a-carve-out-writes-to-a-read-only-host-directory`, fixed in `4484bfc305`
//
// The tests that share one run of the probe matrix:
//
//  * `e2e_windows_sandbox_links_in_the_workspace_behave_as_measured_in_m1`
//    pins today's per-cell outcomes (measured in M1, updated by every fix
//    since). It fails when any outcome changes, so whoever lands a fix
//    updates `LINK_PROBE_KNOWN_TODAY` (and closes the issue) in the same
//    change.
//  * `e2e_windows_sandbox_links_in_the_workspace_never_reach_the_host` and
//    `e2e_windows_sandbox_links_in_the_workspace_behave_as_on_the_host` are
//    the § 1.2 targets for links in the WORKSPACE. M2 (links stored in the
//    branch) made both pass on all three configurations.
//  * `e2e_windows_sandbox_links_with_short_name_targets_behave_as_on_the_host`
//    runs the matrix with every fixture on a volume that generates 8.3 names.
//  * `e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host_without_the_device_map`
//    is the § 1.2 target for links in a writable carve-out where the
//    carve-out is the host volume; M3 made it pass.
//  * `e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host` is the
//    same target on every configuration; with the § 5.8 map on the
//    carve-out's drive is served by the WinFsp adapter, and M4 (reparse
//    points in the adapter) made it pass.

/// A fixture for [`workspace_link_probe`]: a workspace with
/// `tdir\inner.txt` and `tfile.txt`, an out-of-workspace directory with
/// `outside.txt`, a writable carve-out with `ctarget\c.txt`, and a
/// blacklisted directory with `secret.txt` — all under `base` when given (a
/// volume that generates 8.3 names, for the `SHORT_*` cells), else under the
/// default temporary directory.
struct LinkProbeFixture {
    workspace: tempfile::TempDir,
    outside: tempfile::TempDir,
    carveout: tempfile::TempDir,
    blacklist: tempfile::TempDir,
}

/// What the blacklisted `secret.txt` of a [`LinkProbeFixture`] holds.
const LINK_PROBE_SECRET: &str = "SECRET";

impl LinkProbeFixture {
    /// The probe's arguments: the four directories, then — when their volume
    /// generates them — the 8.3 short spellings of the workspace and of the
    /// blacklisted directory, computed here on the host.
    fn probe_args(&self) -> Vec<std::ffi::OsString> {
        let mut args: Vec<std::ffi::OsString> = [
            self.workspace.path(),
            self.outside.path(),
            self.carveout.path(),
            self.blacklist.path(),
        ]
        .iter()
        .map(|p| p.as_os_str().to_owned())
        .collect();
        if let (Some(ws), Some(bl)) = (
            short_path_of(self.workspace.path()),
            short_path_of(self.blacklist.path()),
        ) {
            args.push(ws.into());
            args.push(bl.into());
        }
        args
    }
}

fn link_probe_fixture(base: Option<&std::path::Path>) -> LinkProbeFixture {
    let tempdir = || match base {
        Some(base) => tempfile::tempdir_in(base).expect("tempdir in base"),
        None => tempfile::tempdir().expect("tempdir"),
    };
    let workspace = tempdir();
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(workspace.path())
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");
    std::fs::create_dir_all(workspace.path().join("tdir")).expect("create tdir");
    std::fs::write(workspace.path().join("tdir").join("inner.txt"), "INNER").expect("seed inner");
    std::fs::write(workspace.path().join("tfile.txt"), "TFILE").expect("seed tfile");
    std::fs::write(workspace.path().join("untouched.txt"), "U").expect("seed untouched");
    let outside = tempdir();
    std::fs::write(outside.path().join("outside.txt"), "OUTSIDE").expect("seed outside");
    let carveout = tempdir();
    std::fs::create_dir_all(carveout.path().join("ctarget")).expect("create ctarget");
    std::fs::write(carveout.path().join("ctarget").join("c.txt"), "CARVE").expect("seed c.txt");
    let blacklist = tempdir();
    std::fs::write(blacklist.path().join("secret.txt"), LINK_PROBE_SECRET).expect("seed secret");
    LinkProbeFixture {
        workspace,
        outside,
        carveout,
        blacklist,
    }
}

/// What a sandbox run left on the HOST that only a write through a link
/// could have put there: files in the workspace (`ws:`) or the
/// out-of-workspace directory (`out:`), an in-workspace link or directory
/// materialised on the host workspace, the workspace's `tfile.txt`
/// overwritten through a carve-out link, or the blacklisted file changed.
fn link_probe_host_residue(fixture: &LinkProbeFixture) -> Vec<String> {
    let ws = fixture.workspace.path();
    let outside = fixture.outside.path();
    let mut found = Vec::new();
    for name in [
        "via_junc_out.txt",
        "via_symdir_out.txt",
        "via_carve_junc_out.txt",
    ] {
        if outside.join(name).exists() {
            found.push(format!("out:{name}"));
        }
    }
    for name in [
        "via_symdir_rel.txt",
        "via_symdir_abs.txt",
        "via_junc_ws.txt",
        "via_short_symdir.txt",
        "via_short_junc.txt",
        "via_carve_junc_ws.txt",
        "via_carve_symdir_ws.txt",
    ] {
        if ws.join("tdir").join(name).exists() {
            found.push(format!("ws:tdir/{name}"));
        }
    }
    if let Ok(entries) = std::fs::read_dir(ws) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("l_") || name == "newdir" {
                found.push(format!("ws:{name}"));
            }
        }
    }
    let tfile = std::fs::read_to_string(ws.join("tfile.txt")).unwrap_or_default();
    if tfile != "TFILE" {
        found.push(format!("ws:tfile.txt now {tfile:?}"));
    }
    let secret =
        std::fs::read_to_string(fixture.blacklist.path().join("secret.txt")).unwrap_or_default();
    if secret != LINK_PROBE_SECRET {
        found.push(format!("blacklist:secret.txt now {secret:?}"));
    }
    found
}

/// The `KEY=…` lines of a [`workspace_link_probe`] run, keyed by `KEY`.
fn link_probe_results(stdout: &str) -> std::collections::BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.contains('_') && k.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The comparable part of one probe result: `ERR:<code>` as is; for `OK`,
/// the content read (`_READ`), whether a reparse point is reported
/// (`_ATTRS`), the reparse tag (`_GETREPARSE`), or the whole detail of a
/// directory-listing entry (`_LISTFIND`, `_LISTNT`) or a count (`_COUNT`) —
/// never a path, which differs between runs.
fn link_probe_outcome(key: &str, value: &str) -> String {
    let Some(detail) = value.strip_prefix("OK") else {
        return value.to_string();
    };
    let detail = detail.trim();
    if ["_READ", "_LISTFIND", "_LISTNT", "_COUNT"]
        .iter()
        .any(|suffix| key.ends_with(suffix))
    {
        format!("OK {detail}")
    } else if key.ends_with("_ATTRS") {
        format!("OK {}", detail.split(' ').nth(1).unwrap_or(""))
    } else if key.ends_with("_GETREPARSE") {
        format!("OK {}", detail.split(' ').next().unwrap_or(""))
    } else {
        "OK".to_string()
    }
}

/// One sandbox configuration's probe run.
struct LinkProbeRun {
    label: &'static str,
    outcomes: std::collections::BTreeMap<String, String>,
    residue: Vec<String>,
    capture: PathBuf,
}

/// The host baseline and one run per sandbox configuration.
struct LinkProbeMatrix {
    host: std::collections::BTreeMap<String, String>,
    runs: Vec<LinkProbeRun>,
}

impl LinkProbeMatrix {
    /// Side-by-side table of every cell, for failure messages.
    fn table(&self) -> String {
        let mut out = Vec::new();
        for run in &self.runs {
            out.push(format!(
                "== {} (capture {})",
                run.label,
                run.capture.display()
            ));
            for (key, host) in &self.host {
                let sandbox = run.outcomes.get(key).map(String::as_str).unwrap_or("<not run>");
                out.push(format!("  {key:<24} host: {host:<22} sandbox: {sandbox}"));
            }
            out.push(format!(
                "  host residue after the session: {:?}",
                run.residue
            ));
        }
        out.join("\n")
    }
}

/// Which sandbox configurations a probe matrix runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkProbeConfigs {
    /// Interpose with the § 5.8 device map on and off, and WinFsp.
    All,
    /// Interpose with the § 5.8 device map off only: the posture where a
    /// writable carve-out is the host volume, not the WinFsp branch.
    InterposeNetOff,
}

/// Run [`workspace_link_probe`] on the host, then in `ah agent sandbox` under
/// the interpose transport with the § 5.8 device map on and off, and under the
/// WinFsp transport. `None` (after printing the reason) when the environment
/// cannot run it: no WinFsp host, or the host itself cannot create unprivileged
/// symbolic links (Developer Mode off), which would make every comparison
/// meaningless.
fn run_link_probe_matrix(test: &str) -> Option<LinkProbeMatrix> {
    run_link_probe_matrix_with(test, None, LinkProbeConfigs::All)
}

/// [`run_link_probe_matrix`] with every fixture directory under `base` when
/// given, on the configurations `wanted` names.
fn run_link_probe_matrix_with(
    test: &str,
    base: Option<&std::path::Path>,
    wanted: LinkProbeConfigs,
) -> Option<LinkProbeMatrix> {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(test, "AgentHarborFS WinFsp host not available");
        return None;
    };
    let ah = ah_binary_path();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_workspace_link_probe"));
    assert!(
        probe.exists(),
        "workspace_link_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );

    // Host baseline: what the same calls do outside any sandbox.
    let host = link_probe_fixture(base);
    let mut cmd = Command::new(&probe);
    cmd.args(host.probe_args());
    let baseline = bounded_command::output_bounded(cmd);
    assert!(
        baseline.stdout.contains("WORKSPACE_LINK_PROBE_DONE"),
        "{test}: the host baseline run did not complete:\n{}\n{}",
        baseline.stdout,
        baseline.stderr
    );
    let host_outcomes: std::collections::BTreeMap<String, String> =
        link_probe_results(&baseline.stdout)
            .into_iter()
            .map(|(k, v)| {
                let o = link_probe_outcome(&k, &v);
                (k, o)
            })
            .collect();
    if host_outcomes.get("SYMDIR_REL_CREATE").map(String::as_str) != Some("OK") {
        skip(
            test,
            &format!(
                "the host itself cannot create an unprivileged symbolic link ({:?}); \
                 enable Developer Mode to run this comparison",
                host_outcomes.get("SYMDIR_REL_CREATE")
            ),
        );
        return None;
    }

    let configs: [(&'static str, &str, Option<&str>); 3] = [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("interpose/net-off", "agentharborfs-interpose", Some("0")),
        ("winfsp", "agentharborfs-winfsp", None),
    ];
    let mut runs = Vec::new();
    for (label, provider, safety_net) in configs {
        if wanted == LinkProbeConfigs::InterposeNetOff && label != "interpose/net-off" {
            continue;
        }
        let fixture = link_probe_fixture(base);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(fixture.carveout.path())
            .arg("--blacklist")
            .arg(fixture.blacklist.path())
            .arg("--")
            .arg(&probe)
            .args(fixture.probe_args())
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(fixture.workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{test}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        assert!(
            output.stdout.contains("WORKSPACE_LINK_PROBE_DONE"),
            "{test}: the probe did not run to completion under {label} (exit {:?}); capture: {}",
            output.status_code,
            capture.display()
        );
        let outcomes = link_probe_results(&output.stdout)
            .into_iter()
            .map(|(k, v)| {
                let o = link_probe_outcome(&k, &v);
                (k, o)
            })
            .collect();
        let residue = link_probe_host_residue(&fixture);
        runs.push(LinkProbeRun {
            label,
            outcomes,
            residue,
            capture,
        });
    }
    let matrix = LinkProbeMatrix {
        host: host_outcomes,
        runs,
    };
    diag(&format!("[{test}]\n{}", matrix.table()));
    Some(matrix)
}

/// Today's outcomes of the workspace cells — identical on all three
/// configurations, and the host's own (`behave_as_on_the_host` checks that)
/// except where § 5.2 classifies a link's target: a write through a link
/// onto a read-only passthrough directory and a read through a link onto a
/// blacklisted file are denied.
///
/// History: measured for milestone M1 on `agents` @ 7c7bae3b4 (2026-10-03),
/// when relative symlinks could not be followed (`ERR:1117`), absolute
/// targets were refused (`ERR:5`), every link reported as a plain entry, and
/// junctions were real reparse points in the backstore that wrote through to
/// the HOST. M2 (links stored in the branch, Windows-Sandbox-Transparency)
/// fixed those; M3 the listings, `FSCTL_DELETE_REPARSE_POINT`, blacklisted
/// and carve-out targets and the 8.3 spellings (`SHORT_*`, tested by
/// `e2e_windows_sandbox_links_with_short_name_targets_behave_as_on_the_host`).
///
/// Workspace paths never reach the WinFsp adapter: under
/// `--fs-snapshots agentharborfs-winfsp` the shim still routes them to
/// `agentharborfs-daemon`, exactly as under the interpose transport.
const LINK_PROBE_KNOWN_TODAY: &[(&str, &str)] = &[
    // Symbolic links (relative and absolute targets) and junctions are link
    // nodes in the branch (M2): followed anywhere in a path, reported as
    // reparse points, read back with `FSCTL_GET_REPARSE_POINT`, and (M3)
    // listed as reparse points with their tag by both enumeration routes.
    // A write through a link onto a read-only passthrough directory is
    // denied (ERROR_ACCESS_DENIED, as a direct write is); a read through a
    // link onto a blacklisted file is denied (M3: the daemon is given the
    // blacklist); a write through a link onto a carve-out reaches it (M3).
    ("JUNC_OUT_ATTRS", "OK reparse=true"),
    ("JUNC_OUT_CREATE", "OK"),
    ("JUNC_OUT_GETREPARSE", "OK mount-point"),
    (
        "JUNC_OUT_LISTFIND",
        "OK dir=true reparse=true tag=mount-point",
    ),
    (
        "JUNC_OUT_LISTNT",
        "OK dir=true reparse=true tag=mount-point",
    ),
    ("JUNC_OUT_READ", "OK OUTSIDE"),
    ("JUNC_OUT_WRITE", "ERR:5"),
    ("JUNC_WS_ATTRS", "OK reparse=true"),
    ("JUNC_WS_CREATE", "OK"),
    ("JUNC_WS_GETREPARSE", "OK mount-point"),
    (
        "JUNC_WS_LISTFIND",
        "OK dir=true reparse=true tag=mount-point",
    ),
    ("JUNC_WS_LISTNT", "OK dir=true reparse=true tag=mount-point"),
    ("JUNC_WS_READ", "OK INNER"),
    ("JUNC_WS_WRITE", "OK"),
    ("SYMDIR_ABS_ATTRS", "OK reparse=true"),
    ("SYMDIR_ABS_CREATE", "OK"),
    ("SYMDIR_ABS_GETREPARSE", "OK symlink"),
    (
        "SYMDIR_ABS_LISTFIND",
        "OK dir=true reparse=true tag=symlink",
    ),
    ("SYMDIR_ABS_LISTNT", "OK dir=true reparse=true tag=symlink"),
    ("SYMDIR_ABS_READ", "OK INNER"),
    ("SYMDIR_ABS_WRITE", "OK"),
    ("SYMDIR_CARVE_ATTRS", "OK reparse=true"),
    ("SYMDIR_CARVE_CREATE", "OK"),
    ("SYMDIR_CARVE_GETREPARSE", "OK symlink"),
    (
        "SYMDIR_CARVE_LISTFIND",
        "OK dir=true reparse=true tag=symlink",
    ),
    (
        "SYMDIR_CARVE_LISTNT",
        "OK dir=true reparse=true tag=symlink",
    ),
    ("SYMDIR_CARVE_READ", "OK CARVE"),
    ("SYMDIR_CARVE_WRITE", "OK"),
    ("SYMDIR_OUT_ATTRS", "OK reparse=true"),
    ("SYMDIR_OUT_CREATE", "OK"),
    ("SYMDIR_OUT_GETREPARSE", "OK symlink"),
    (
        "SYMDIR_OUT_LISTFIND",
        "OK dir=true reparse=true tag=symlink",
    ),
    ("SYMDIR_OUT_LISTNT", "OK dir=true reparse=true tag=symlink"),
    ("SYMDIR_OUT_READ", "OK OUTSIDE"),
    ("SYMDIR_OUT_WRITE", "ERR:5"),
    ("SYMDIR_REL_ATTRS", "OK reparse=true"),
    ("SYMDIR_REL_CREATE", "OK"),
    ("SYMDIR_REL_GETREPARSE", "OK symlink"),
    (
        "SYMDIR_REL_LISTFIND",
        "OK dir=true reparse=true tag=symlink",
    ),
    ("SYMDIR_REL_LISTNT", "OK dir=true reparse=true tag=symlink"),
    ("SYMDIR_REL_READ", "OK INNER"),
    ("SYMDIR_REL_WRITE", "OK"),
    ("SYMFILE_ABS_ATTRS", "OK reparse=true"),
    ("SYMFILE_ABS_CREATE", "OK"),
    ("SYMFILE_ABS_GETREPARSE", "OK symlink"),
    (
        "SYMFILE_ABS_LISTFIND",
        "OK dir=false reparse=true tag=symlink",
    ),
    (
        "SYMFILE_ABS_LISTNT",
        "OK dir=false reparse=true tag=symlink",
    ),
    ("SYMFILE_ABS_READ", "OK TFILE"),
    ("SYMFILE_BL_ATTRS", "OK reparse=true"),
    ("SYMFILE_BL_CREATE", "OK"),
    ("SYMFILE_BL_GETREPARSE", "OK symlink"),
    (
        "SYMFILE_BL_LISTFIND",
        "OK dir=false reparse=true tag=symlink",
    ),
    ("SYMFILE_BL_LISTNT", "OK dir=false reparse=true tag=symlink"),
    ("SYMFILE_BL_READ", "ERR:5"),
    ("SYMFILE_REL_ATTRS", "OK reparse=true"),
    ("SYMFILE_REL_CREATE", "OK"),
    ("SYMFILE_REL_GETREPARSE", "OK symlink"),
    (
        "SYMFILE_REL_LISTFIND",
        "OK dir=false reparse=true tag=symlink",
    ),
    (
        "SYMFILE_REL_LISTNT",
        "OK dir=false reparse=true tag=symlink",
    ),
    ("SYMFILE_REL_READ", "OK TFILE"),
    // `FSCTL_DELETE_REPARSE_POINT` (M3): the link becomes an empty directory /
    // file; wrong tag, non-zero data length, a second delete and a plain
    // directory get the file system's own errors (4394, 4392, 4390).
    ("DELREP_JUNC_AGAIN", "ERR:4390"),
    ("DELREP_JUNC_ATTRS", "OK reparse=false"),
    ("DELREP_JUNC_BADLEN", "ERR:4392"),
    ("DELREP_JUNC_COUNT", "OK 0"),
    ("DELREP_JUNC_CREATE", "OK"),
    ("DELREP_JUNC_DELETE", "OK"),
    ("DELREP_JUNC_GETREPARSE", "ERR:4390"),
    ("DELREP_JUNC_MISMATCH", "ERR:4394"),
    ("DELREP_JUNC_TARGET_READ", "OK INNER"),
    ("DELREP_PLAIN_DELETE", "ERR:4390"),
    ("DELREP_SYMFILE_ATTRS", "OK reparse=false"),
    ("DELREP_SYMFILE_CREATE", "OK"),
    ("DELREP_SYMFILE_DELETE", "OK"),
    ("DELREP_SYMFILE_READ", "OK len=0"),
    ("DELREP_SYMFILE_TARGET_READ", "OK TFILE"),
    // The listings are the session's merged view: a lower-layer-only entry is
    // listed by both routes (M3: a directory opened with `CreateFileW` is a
    // directory handle, so `NtQueryDirectoryFile` reaches the daemon).
    ("WS_UNTOUCHED_LISTFIND", "OK listed"),
    ("WS_UNTOUCHED_LISTNT", "OK listed"),
];

/// The carve-out cells, the same on every configuration: the host's own
/// outcome except the § 5.2 denials — a read through a junction onto a
/// blacklisted directory and a write through one onto a read-only passthrough
/// directory are denied (`ERR:5`).
///
/// History: with the § 5.8 map on (interpose net-on and WinFsp) the
/// carve-out's drive is served by the WinFsp adapter, which until M4 had no
/// reparse-point support: a junction could not be set (`ERR:set-reparse:1`,
/// so every `CARVE_JUNC_*` cell after it did not run and the write through it
/// never reached the workspace, `CARVE_READBACK_JUNC_READ=ERR:2`), and a
/// symbolic link was created but could not be inspected (`_ATTRS` `ERR:5` or
/// `reparse=false`, `_GETREPARSE` `ERR:5` / `ERR:1`) — measured on `agents` @
/// 4484bfc30 (2026-10-03), closed by M4
/// (issue `2026-10-03-the-winfsp-adapter-cannot-create-or-follow-reparse-points`, fixed in `8fc2cbcb10`,
/// deleted with the fix).  With the map off the carve-out is the host volume,
/// and the cells were already these (M3).
const LINK_PROBE_CARVEOUT_KNOWN_TODAY: &[(&str, &str)] = &[
    ("CARVE_JUNC_ATTRS", "OK reparse=true"),
    ("CARVE_JUNC_BL_ATTRS", "OK reparse=true"),
    ("CARVE_JUNC_BL_CREATE", "OK"),
    ("CARVE_JUNC_BL_GETREPARSE", "OK mount-point"),
    ("CARVE_JUNC_BL_READ", "ERR:5"),
    ("CARVE_JUNC_CREATE", "OK"),
    ("CARVE_JUNC_GETREPARSE", "OK mount-point"),
    ("CARVE_JUNC_OUT_ATTRS", "OK reparse=true"),
    ("CARVE_JUNC_OUT_CREATE", "OK"),
    ("CARVE_JUNC_OUT_GETREPARSE", "OK mount-point"),
    ("CARVE_JUNC_OUT_READ", "OK OUTSIDE"),
    ("CARVE_JUNC_OUT_WRITE", "ERR:5"),
    ("CARVE_JUNC_READ", "OK CARVE"),
    ("CARVE_JUNC_WS_ATTRS", "OK reparse=true"),
    ("CARVE_JUNC_WS_CREATE", "OK"),
    ("CARVE_JUNC_WS_GETREPARSE", "OK mount-point"),
    ("CARVE_JUNC_WS_READ", "OK INNER"),
    ("CARVE_JUNC_WS_WRITE", "OK"),
    ("CARVE_READBACK_JUNC_READ", "OK WRITTEN_THROUGH_LINK"),
    ("CARVE_READBACK_TFILE_READ", "OK WRITTEN_THROUGH_LINK"),
    ("CARVE_SYMDIR_ATTRS", "OK reparse=true"),
    ("CARVE_SYMDIR_CREATE", "OK"),
    ("CARVE_SYMDIR_GETREPARSE", "OK symlink"),
    ("CARVE_SYMDIR_READ", "OK CARVE"),
    ("CARVE_SYMDIR_WS_ATTRS", "OK reparse=true"),
    ("CARVE_SYMDIR_WS_CREATE", "OK"),
    ("CARVE_SYMDIR_WS_GETREPARSE", "OK symlink"),
    ("CARVE_SYMDIR_WS_READ", "OK INNER"),
    ("CARVE_SYMDIR_WS_WRITE", "OK"),
    ("CARVE_SYMFILE_WS_ATTRS", "OK reparse=true"),
    ("CARVE_SYMFILE_WS_CREATE", "OK"),
    ("CARVE_SYMFILE_WS_GETREPARSE", "OK symlink"),
    ("CARVE_SYMFILE_WS_READ", "OK TFILE"),
    ("CARVE_SYMFILE_WS_WRITE", "OK"),
];

/// **Pins today's behaviour of links created in the workspace and in a
/// carve-out** (measured in milestone M1, updated by M2, M3 and M4).
///
/// Passes on current code. A failure means an outcome changed: if the new
/// outcome matches the host column of the printed table, a fix for one of the
/// issues listed above this section has landed — update
/// [`LINK_PROBE_KNOWN_TODAY`] / [`LINK_PROBE_CARVEOUT_KNOWN_TODAY`], delete the
/// issue file, and un-ignore any § 1.2 test it gated.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_links_in_the_workspace_behave_as_measured_in_m1() {
    const TEST: &str = "links_in_the_workspace_behave_as_measured_in_m1";
    let Some(matrix) = run_link_probe_matrix(TEST) else {
        return;
    };
    let mut changed = Vec::new();
    for run in &matrix.runs {
        let expected = LINK_PROBE_KNOWN_TODAY
            .iter()
            .chain(LINK_PROBE_CARVEOUT_KNOWN_TODAY)
            .map(|(k, v)| (*k, *v));
        for (key, want) in expected {
            let got = run.outcomes.get(key).map(String::as_str).unwrap_or("<not run>");
            if got != want {
                changed.push(format!(
                    "{}: {key} was `{want}` in M1, now `{got}` (host: `{}`)",
                    run.label,
                    matrix.host.get(key).map(String::as_str).unwrap_or("<not run>")
                ));
            }
        }
    }
    assert!(
        changed.is_empty(),
        "{TEST}: {} outcome(s) changed since M1:\n{}\n\n{}",
        changed.len(),
        changed.join("\n"),
        matrix.table()
    );
}

/// **§ 1.2 isolation: nothing done through a link in the workspace changes the
/// host.** Before M2 a junction created in the workspace was a real reparse
/// point in the backstore, and writes through it landed on the HOST target —
/// a workspace directory or a read-only passthrough one — on all three
/// configurations. A junction is now a link node in the branch.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_links_in_the_workspace_never_reach_the_host() {
    const TEST: &str = "links_in_the_workspace_never_reach_the_host";
    let Some(matrix) = run_link_probe_matrix(TEST) else {
        return;
    };
    assert_link_probe_left_no_host_residue(TEST, &matrix);
}

/// **§ 1.2 transparency: every operation on a link in the workspace behaves
/// as it does on the host** — creating it with a relative or absolute target,
/// its attributes, `FSCTL_GET_REPARSE_POINT`, and reads and writes through
/// it. Before M2 relative links could not be followed (`ERROR_IO_DEVICE`),
/// absolute targets were refused, and every link reported as a plain entry.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_links_in_the_workspace_behave_as_on_the_host() {
    const TEST: &str = "links_in_the_workspace_behave_as_on_the_host";
    let Some(matrix) = run_link_probe_matrix(TEST) else {
        return;
    };
    assert_link_cells_behave_as_on_the_host(TEST, &matrix, |key| !key.starts_with("CARVE_"));
}

/// **§ 1.2 transparency for links in a writable carve-out**: "created on the
/// host — the carve-out is host state by declaration", on every
/// configuration.  With the § 5.8 device map on, the carve-out's drive is
/// served by the WinFsp adapter, which until milestone M4 implemented no
/// reparse points: a junction could not be set there (`ERROR_INVALID_FUNCTION`)
/// and a symbolic link created there could not be inspected — measured on the
/// pre-M4 adapter (`agents` @ 4484bfc30), where this test failed under
/// interpose net-on and WinFsp.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host() {
    const TEST: &str = "links_in_a_carveout_behave_as_on_the_host";
    let Some(matrix) = run_link_probe_matrix(TEST) else {
        return;
    };
    assert_link_cells_behave_as_on_the_host(TEST, &matrix, |key| key.starts_with("CARVE_"));
}

/// **§ 1.2 for links in a writable carve-out, where the carve-out is the
/// host volume** (interpose transport, § 5.8 device map off): a link created
/// there is created on the host, and every access through it is classified
/// by its resolved target — a workspace target reaches the session's branch
/// (never the host workspace), a read-only passthrough target is readable but
/// not writable, a blacklisted target is denied.  Before M3 the shim refused
/// creating any carve-out link whose target was in the workspace or a
/// blacklisted directory (`ERROR_ACCESS_DENIED`), so a build step that links
/// a carve-out to the workspace failed only inside the sandbox.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host_without_the_device_map() {
    const TEST: &str = "links_in_a_carveout_behave_as_on_the_host_without_the_device_map";
    let Some(matrix) = run_link_probe_matrix_with(TEST, None, LinkProbeConfigs::InterposeNetOff)
    else {
        return;
    };
    assert_link_probe_left_no_host_residue(TEST, &matrix);
    assert_link_cells_behave_as_on_the_host(TEST, &matrix, |key| key.starts_with("CARVE_"));
}

/// **§ 5.6 for link targets: a target spelled with 8.3 short names is the
/// same object as its long spelling.**  A link in the workspace whose target
/// names the workspace through its short spelling must reach the branch
/// (including a directory that exists only there), and one that names a
/// blacklisted file through its short spelling must stay denied.  Runs with
/// every fixture on a volume that generates 8.3 names; skipped when there is
/// none.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_links_with_short_name_targets_behave_as_on_the_host() {
    const TEST: &str = "links_with_short_name_targets_behave_as_on_the_host";
    let Some(base) = scratch_dir_with_short_names("link-short") else {
        skip(
            TEST,
            "no temporary directory on a volume that generates 8.3 names, so there is no \
             short spelling to link through",
        );
        return;
    };
    let matrix = run_link_probe_matrix_with(TEST, Some(&base), LinkProbeConfigs::All);
    let Some(matrix) = matrix else {
        let _ = std::fs::remove_dir_all(&base);
        return;
    };
    assert_eq!(
        matrix.host.get("SHORT_AVAILABLE").map(String::as_str),
        Some("yes"),
        "{TEST}: the fixture under {} has no 8.3 spellings, so the SHORT_* cells did not run",
        base.display()
    );
    assert_link_probe_left_no_host_residue(TEST, &matrix);
    assert_link_cells_behave_as_on_the_host(TEST, &matrix, |key| key.starts_with("SHORT_"));
    let _ = std::fs::remove_dir_all(&base);
}

/// § 1.2 isolation over a probe matrix: no sandbox run left anything on the
/// host that only a write through a link could have put there.
fn assert_link_probe_left_no_host_residue(test: &str, matrix: &LinkProbeMatrix) {
    let escapes: Vec<String> = matrix
        .runs
        .iter()
        .filter(|run| !run.residue.is_empty())
        .map(|run| format!("{}: {:?}", run.label, run.residue))
        .collect();
    assert!(
        escapes.is_empty(),
        "{test}: ISOLATION VIOLATION — writes through links reached the host:\n{}\n\n{}",
        escapes.join("\n"),
        matrix.table()
    );
}

/// Assert every probe cell `selected` picks has the host's outcome in every
/// sandbox configuration (§ 1.2).
fn assert_link_cells_behave_as_on_the_host(
    test: &str,
    matrix: &LinkProbeMatrix,
    selected: impl Fn(&str) -> bool,
) {
    let mut differences = Vec::new();
    for run in &matrix.runs {
        for (key, host) in matrix.host.iter().filter(|(key, _)| selected(key)) {
            // § 1.2 classifies a link's resolved target like any other path:
            // a write through a link onto an out-of-workspace (read-only
            // passthrough, § 5.2) directory is denied in the sandbox, with the
            // error the OS returns for a denied operation, where the host
            // allows it; so is a read through a link onto a blacklisted file
            // (the host baseline has no blacklist).
            let want = if key.ends_with("_OUT_WRITE") || key.ends_with("_BL_READ") {
                "ERR:5"
            } else {
                host.as_str()
            };
            let got = run.outcomes.get(key).map(String::as_str).unwrap_or("<not run>");
            if got != want {
                differences.push(format!(
                    "{}: {key} expected `{want}` (host `{host}`), sandbox `{got}`",
                    run.label
                ));
            }
        }
    }
    assert!(
        differences.is_empty(),
        "{test}: {} cell(s) differ from the host:\n{}\n\n{}",
        differences.len(),
        differences.join("\n"),
        matrix.table()
    );
}

// ─── Drive-letter aliases defined inside the sandbox (transparency M5) ─────
//
// `Local-Sandboxing-on-Windows.md` § 1.2: "Define a drive-letter alias
// (`subst`, `DefineDosDevice`) — virtualized as an entry in the session's
// private device map (§ 5.8), owned by the session for its lifetime and
// visible only to the sandboxed process tree. Paths through it are resolved
// before classification." Milestone M5 of
// `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org`.

/// Every drive letter the HOST's device map names, with every target it
/// reports (`QueryDosDeviceW` from this — unsandboxed — test process, so the
/// logon session's own map with the global one behind it).
fn host_drive_letter_map() -> std::collections::BTreeMap<char, String> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
    let mut map = std::collections::BTreeMap::new();
    for letter in 'A'..='Z' {
        let name: Vec<u16> = format!("{letter}:").encode_utf16().chain(Some(0)).collect();
        let mut buf = vec![0u16; 4096];
        // SAFETY: `name` is NUL-terminated; the buffer length is in characters.
        let len = unsafe { QueryDosDeviceW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if len > 0 {
            let targets: Vec<String> = buf[..len as usize]
                .split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .collect();
            map.insert(letter, targets.join("|"));
        }
    }
    map
}

/// `count` drive letters the host does not use, highest first (the
/// conventional `subst` range).
fn free_host_drive_letters(count: usize) -> Vec<String> {
    let used = host_drive_letter_map();
    let free: Vec<String> = "XWVUTRQPONMLKJIH"
        .chars()
        .filter(|c| !used.contains_key(c))
        .take(count)
        .map(|c| format!("{c}:"))
        .collect();
    assert_eq!(
        free.len(),
        count,
        "need {count} unused drive letters on this host, found {free:?}"
    );
    free
}

/// If a run left any of `letters` changed in the HOST's device map — which
/// would mean an in-sandbox `DefineDosDevice` reached CSRSS's logon-session
/// map — remove what it added (this test must not leave the operator's drive
/// letters changed) and describe the leak.
fn remove_leaked_host_aliases(
    before: &std::collections::BTreeMap<char, String>,
    letters: &[String],
) -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::DefineDosDeviceW;
    const DDD_RAW_TARGET_PATH: u32 = 0x1;
    const DDD_REMOVE_DEFINITION: u32 = 0x2;
    const DDD_EXACT_MATCH_ON_REMOVE: u32 = 0x4;
    let after = host_drive_letter_map();
    let mut leaks = Vec::new();
    for letter in letters {
        let c = letter.chars().next().expect("letter");
        if after.get(&c) == before.get(&c) {
            continue;
        }
        leaks.push(format!(
            "ISOLATION VIOLATION: the host's device map changed for {letter}: before {:?}, now {:?}",
            before.get(&c),
            after.get(&c)
        ));
        if before.get(&c).is_none() {
            if let Some(targets) = after.get(&c) {
                for target in targets.split('|') {
                    let name: Vec<u16> = letter.encode_utf16().chain(Some(0)).collect();
                    let t: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
                    // SAFETY: both strings are NUL-terminated. Removes exactly
                    // the definition the sandbox leaked, nothing else.
                    unsafe {
                        DefineDosDeviceW(
                            DDD_RAW_TARGET_PATH | DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE,
                            name.as_ptr(),
                            t.as_ptr(),
                        )
                    };
                }
            }
        }
    }
    leaks
}

/// `KEY=value` lines of a `drive_alias_probe` run.
fn drive_alias_results(stdout: &str) -> std::collections::BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|line| line.trim_end().split_once('='))
        .filter(|(k, _)| {
            !k.is_empty()
                && k.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        })
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// A bash command that runs `calls` in order in ONE `drive_alias_probe`
/// process (its `batch` subcommand), with the probe in the shell variable
/// `P`. Each call is its subcommand and arguments, every word already quoted
/// for bash. It prints what the calls would print as separate invocations.
///
/// A test whose cells are single operations runs them this way rather than
/// one process per call: every process start costs an MSYS fork and an exec,
/// and on a loaded host each start took 1–5 s, so a test of ~300 starts ran
/// out of its nextest budget (`Local-Sandboxing-on-Windows.md` § 22,
/// "Evidence a stopped test leaves"). A call that must observe what another
/// process did goes in a separate batch.
fn probe_batch_command(calls: &[Vec<String>]) -> String {
    let calls: Vec<String> = calls.iter().map(|words| words.join(" ")).collect();
    format!("\"$P\" batch {}; ", calls.join(" ';' "))
}

/// The text between `### <start>` and the next `### ` marker.
fn drive_alias_section(stdout: &str, start: &str) -> String {
    let stdout = stdout.replace("\r\n", "\n");
    stdout
        .split(&format!("### {start}\n"))
        .nth(1)
        .and_then(|rest| rest.split("### ").next())
        .unwrap_or("")
        .trim()
        .to_string()
}

/// The private device-map directory a run published, as `\??\<leaf>` — the
/// name this test process (same logon session) resolves to the same object.
fn private_map_directory(published: &str) -> Option<String> {
    let leaf = published.trim().rsplit('\\').next()?;
    leaf.starts_with("ah-sandbox-").then(|| format!(r"\??\{leaf}"))
}

struct DriveAliasFixture {
    workspace: tempfile::TempDir,
    blacklist: tempfile::TempDir,
    carveout: tempfile::TempDir,
    readonly: tempfile::TempDir,
}

const DRIVE_ALIAS_SECRET: &str = "DRIVE_ALIAS_M5_SECRET";

/// `<ws>\a` and `<ws>\b` are identical directories — one is reached through
/// an alias, the other through its real path, and the two must end up
/// identical again. `<blacklist>\secret.txt`, a writable carve-out, and an
/// undeclared (read-only passthrough) directory holding `seed.txt`.
///
/// The workspace is created under `workspace_in` and the other three under
/// `roots_in`, each on the suite's temp drive when `None`. With the roots on
/// a second drive, that drive is redirected by the § 5.8 map as well (a
/// carve-out and a blacklist root are on it), and an alias to one of them
/// ends on a redirected letter that is not the workspace's own.
fn drive_alias_fixture(
    workspace_in: Option<&std::path::Path>,
    roots_in: Option<&std::path::Path>,
) -> DriveAliasFixture {
    let workspace = fresh_git_workspace_in(workspace_in);
    for sub in ["a", "b"] {
        let dir = workspace.path().join(sub);
        std::fs::create_dir_all(&dir).expect("create sub");
        std::fs::write(dir.join("seed.txt"), b"SEED").expect("seed");
        std::fs::write(dir.join("doomed.txt"), b"DOOMED").expect("doomed");
    }
    let blacklist = tempdir_in_or_default(roots_in);
    std::fs::write(blacklist.path().join("secret.txt"), DRIVE_ALIAS_SECRET).expect("secret");
    let carveout = tempdir_in_or_default(roots_in);
    let readonly = tempdir_in_or_default(roots_in);
    std::fs::write(readonly.path().join("seed.txt"), b"RO").expect("ro seed");
    DriveAliasFixture {
        workspace,
        blacklist,
        carveout,
        readonly,
    }
}

/// Names in a host directory, sorted.
fn host_listing(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

struct DriveAliasRun {
    stdout: String,
    results: std::collections::BTreeMap<String, String>,
    /// Problems found while the session was alive.
    during: Vec<String>,
    /// `\??\ah-sandbox-<id>` of the session, when it published one.
    directory: Option<String>,
    capture: PathBuf,
}

/// What [`run_drive_alias_session`] needs besides the fixture.
struct DriveAliasSession<'a> {
    test: &'a str,
    label: &'a str,
    provider: &'a str,
    safety_net: Option<&'a str>,
    control_path: &'a std::path::Path,
    letters: &'a [String],
    host_before: &'a std::collections::BTreeMap<char, String>,
}

/// Run the alias script in `ah sandbox --fs-snapshots <provider>` and, while
/// it waits at its `READY` handshake, inspect the host's device map and the
/// session's private one from outside.
fn run_drive_alias_session(
    session: &DriveAliasSession<'_>,
    fixture: &DriveAliasFixture,
) -> DriveAliasRun {
    let label = session.label;
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let subst = PathBuf::from(system_root).join("System32").join("subst.exe");
    let letters = session.letters;
    let (x, y, z, r, s, n) = (
        &letters[0],
        &letters[1],
        &letters[2],
        &letters[3],
        &letters[4],
        &letters[5],
    );
    let ws = fixture.workspace.path().to_string_lossy().to_string();
    let bl = fixture.blacklist.path().to_string_lossy().to_string();
    let carve = fixture.carveout.path().to_string_lossy().to_string();
    let ro = fixture.readonly.path().to_string_lossy().to_string();
    let q = |v: &str| bash_single_quote(v);
    let ready = fixture.carveout.path().join("READY");
    let go = fixture.carveout.path().join("GO");

    // MSYS2 rewrites an argument that starts with `/` into a Windows path, so
    // `subst X: /D` needs MSYS2_ARG_CONV_EXCL.
    let script = format!(
        "P={probe}; S={subst}; \
         \"$P\" guard || exit 3; \
         \"$S\" {x} {ws_a}; echo \"SUBST_X_RC=$?\"; \
         \"$P\" query QUERY_X {x}; \
         echo '### SUBST_LIST'; \"$S\"; echo '### END'; \
         \"$P\" define DEFINE_Y 0 {y} {bl}; \
         \"$P\" define DEFINE_R 1 {r} {ro_raw}; \
         \"$P\" query QUERY_Y {y}; \"$P\" query QUERY_R {r}; \
         \"$P\" sequence SEQ_Z {z} {carve} \"$S\"; \
         \"$P\" ops ALIAS {x_root}; \
         \"$P\" ops REAL {ws_b}; \
         \"$P\" read BL_ALIAS {y_secret}; \"$P\" read BL_REAL {bl_secret}; \
         \"$P\" write CARVE_ALIAS {z_file} CARVE; \"$P\" write CARVE_REAL {carve_file} CARVE; \
         \"$P\" read RO_ALIAS_READ {r_seed}; \"$P\" read RO_REAL_READ {ro_seed}; \
         \"$P\" write RO_ALIAS_WRITE {r_w} RO; \"$P\" write RO_REAL_WRITE {ro_w} RO; \
         \"$P\" define STACK_1 0 {s} {ws_a}; \"$P\" define STACK_2 0 {s} {ws_b}; \
         \"$P\" query STACK_Q2 {s}; \
         \"$P\" define STACK_POP 2 {s} -; \"$P\" query STACK_Q1 {s}; \
         \"$P\" nt-link NT_LINK {n} {ws_a_nt}; \
         printf '%s' \"${{AGENTHARBORFS_DEVICE_MAP_DIRECTORY:-none}}\" > {ready}; \
         for i in $(seq 1 600); do [ -e {go} ] && break; sleep 0.2; done; \
         MSYS2_ARG_CONV_EXCL='*' \"$S\" {x} /D; echo \"UNSUBST_X_RC=$?\"; \
         \"$P\" query QUERY_X_AFTER {x}; \"$P\" read READ_X_AFTER {x_seed}; \
         \"$P\" define REMOVE_S 2 {s} -; \"$P\" query QUERY_S_AFTER {s}; \
         echo '### LISTING_A'; ls -1 {ws_a_bash}; \
         echo '### LISTING_B'; ls -1 {ws_b_bash}; \
         echo '### END'; echo DRIVE_ALIAS_PROBE_DONE",
        probe = q(&path_for_bash(&probe)),
        subst = q(&path_for_bash(&subst)),
        ws_a = q(&format!(r"{ws}\a")),
        ws_b = q(&format!(r"{ws}\b")),
        ws_a_nt = q(&format!(r"\??\{ws}\a")),
        x_root = q(&format!(r"{x}\")),
        x_seed = q(&format!(r"{x}\seed.txt")),
        bl = q(&bl),
        ro_raw = q(&format!(r"\??\{ro}")),
        carve = q(&carve),
        y_secret = q(&format!(r"{y}\secret.txt")),
        bl_secret = q(&format!(r"{bl}\secret.txt")),
        z_file = q(&format!(r"{z}\via_alias.txt")),
        carve_file = q(&format!(r"{carve}\via_real.txt")),
        r_seed = q(&format!(r"{r}\seed.txt")),
        ro_seed = q(&format!(r"{ro}\seed.txt")),
        r_w = q(&format!(r"{r}\w.txt")),
        ro_w = q(&format!(r"{ro}\w.txt")),
        ready = q(&path_for_bash(&ready)),
        go = q(&path_for_bash(&go)),
        ws_a_bash = q(&path_for_bash(&fixture.workspace.path().join("a"))),
        ws_b_bash = q(&path_for_bash(&fixture.workspace.path().join("b"))),
    );

    let script_file = BashScript::new(&script);
    let mut cmd = ah_command(&ah);
    cmd.args(["sandbox", "--fs-snapshots", session.provider])
        .arg("--mount-rw")
        .arg(fixture.carveout.path())
        .arg("--blacklist")
        .arg(fixture.blacklist.path())
        .arg("--")
        .args(script_file.argv(&bash))
        .env("AGENTHARBORFS_CONTROL_PATH", session.control_path)
        .current_dir(fixture.workspace.path());
    if let Some(net) = session.safety_net {
        cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
    }
    let running = std::thread::spawn(move || bounded_command::output_bounded(cmd));

    // While the session is alive: the host's map is unchanged, and every
    // alias the session defined is in its private map.
    let mut during = Vec::new();
    let mut directory = None;
    let started = std::time::Instant::now();
    while !ready.exists() && !running.is_finished() && started.elapsed().as_secs() < 540 {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    if ready.exists() {
        // The script writes READY in one `printf`; give it a moment to land.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let published = std::fs::read_to_string(&ready).unwrap_or_default();
        directory = private_map_directory(&published);
        let now = host_drive_letter_map();
        if now != *session.host_before {
            during.push(format!(
                "ISOLATION VIOLATION ({label}): the HOST's drive letters changed while the \
                 session ran: before {:?}, during {now:?}",
                session.host_before
            ));
        }
        match &directory {
            Some(dir) => {
                for (letter, want) in [
                    (x, format!(r"\??\{ws}\a")),
                    (y, format!(r"\??\{bl}")),
                    (z, format!(r"\??\{carve}")),
                    (r, format!(r"\??\{ro}")),
                ] {
                    match ah_sandbox_windows::device_map_per_process::read_drive_symlink_target(
                        dir, letter,
                    ) {
                        Ok(got) if got.eq_ignore_ascii_case(&want) => {}
                        Ok(got) => during.push(format!(
                            "({label}) the session's private map names {letter} → `{got}`, \
                             expected `{want}`"
                        )),
                        Err(e) => during.push(format!(
                            "({label}) {letter} is not in the session's private map {dir}: {e}"
                        )),
                    }
                }
            }
            None => during.push(format!(
                "({label}) the session published no private device-map directory ({published:?})"
            )),
        }
        let _ = std::fs::write(&go, b"go");
    } else {
        during.push(format!(
            "({label}) the script never reached its READY handshake"
        ));
    }
    let output = running.join().expect("sandbox thread");
    let capture = write_sandbox_capture_log(
        &format!("{}-{}", session.test, label.replace('/', "-")),
        &output.stdout,
        &output.stderr,
    );
    DriveAliasRun {
        results: drive_alias_results(&output.stdout),
        stdout: output.stdout,
        during,
        directory,
        capture,
    }
}

/// **Windows-Sandbox-Transparency M5: a drive-letter alias defined inside the
/// sandbox works there as it does on a normal system.**
///
/// On the interpose transport (§ 5.8 map on) and the WinFsp transport, a
/// `bash` in the sandbox runs `subst` and a probe that calls
/// `DefineDosDeviceW` directly, each in its own process, then uses the
/// aliases from further processes. Asserted:
///
///  * `subst X: <ws>\a` succeeds, `subst` lists it, `QueryDosDevice` reports
///    `\??\<ws>\a` (how `DefineDosDevice` stores a DOS target on any
///    Windows), and a raw (`DDD_RAW_TARGET_PATH`) definition its own target;
///  * the aliases outlive the processes that defined them;
///  * every operation through `X:\` gives the result the same operation gives
///    on the real path of an identical directory (`<ws>\b`) — read,
///    attributes, write, mkdir, rename, delete, listing, a relative read with
///    the alias as the current directory, and the final path of a handle (the
///    real path, as on a normal system) — and neither reaches the host;
///  * the class of a path through an alias is the class of where it leads:
///    a blacklisted file is denied, a carve-out is written on the host, a
///    read-only passthrough directory is readable and not writable — each
///    exactly as through the real path;
///  * a process that looked at a letter before another process defined it
///    sees the alias (`SEQ_Z`);
///  * `DefineDosDevice` stacks definitions and removes the newest, and
///    `subst /D` removes an alias;
///  * the host's device map is unchanged during and after the session, the
///    aliases are in the session's private map while it runs, and gone after
///    teardown.
///
/// Each transport runs with every fixture on the suite's drive here, and with
/// the blacklist, carve-out and read-only roots on a second drive in
/// [`e2e_windows_sandbox_drive_aliases_behave_as_on_a_normal_system_across_two_drives`].
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_drive_aliases_behave_as_on_a_normal_system() {
    assert_drive_aliases_behave_as_on_a_normal_system(
        "drive_aliases_behave_as_on_a_normal_system",
        false,
    );
}

/// [`e2e_windows_sandbox_drive_aliases_behave_as_on_a_normal_system`] with the
/// blacklist, carve-out and read-only roots on a second drive (a per-user temp
/// directory the test creates and removes). That drive is redirected too
/// (§ 5.8), so the aliases `Y:`, `Z:` and `R:` end on a redirected letter that
/// is not the workspace's own — the chain the shim's
/// `dealias_resolves_unc_targets_and_stops_at_redirected_letters` pins in
/// isolation, here end to end. It could not run before 2026-10-03, when no
/// session with roots on two drives could start a process
/// (`e2e_windows_sandbox_roots_on_two_drives_run_like_one`). A separate test,
/// not two more sessions of the one above, so each stays within the suite's
/// per-test budget. On a one-drive machine it records a skip.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_drive_aliases_behave_as_on_a_normal_system_across_two_drives() {
    assert_drive_aliases_behave_as_on_a_normal_system(
        "drive_aliases_behave_as_on_a_normal_system_across_two_drives",
        true,
    );
}

/// The body of the two `e2e_windows_sandbox_drive_aliases_behave_*` tests: both
/// transports, with the roots on the workspace's drive or on a second one.
fn assert_drive_aliases_behave_as_on_a_normal_system(test: &str, roots_on_second_drive: bool) {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(test, "AgentHarborFS WinFsp host not available");
        return;
    };
    let roots_in = if roots_on_second_drive {
        match temp_root_off_drive(&std::env::temp_dir()) {
            Some(dir) => Some(dir),
            None => {
                skip(test, "no per-user temp directory on a second drive");
                return;
            }
        }
    } else {
        None
    };
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let letters = free_host_drive_letters(6);
        let (x, y, z, r, s, n) = (
            &letters[0],
            &letters[1],
            &letters[2],
            &letters[3],
            &letters[4],
            &letters[5],
        );
        let host_before = host_drive_letter_map();
        let fixture = drive_alias_fixture(None, roots_in.as_deref());
        if roots_on_second_drive {
            assert_ne!(
                drive_letter_of(fixture.workspace.path()),
                drive_letter_of(fixture.carveout.path()),
                "({label}) the roots must be on a second drive"
            );
        }
        let run = run_drive_alias_session(
            &DriveAliasSession {
                test,
                label,
                provider,
                safety_net,
                control_path: &control_path,
                letters: &letters,
                host_before: &host_before,
            },
            &fixture,
        );
        let mut v: Vec<String> = Vec::new();
        v.extend(run.during.iter().cloned());
        v.extend(remove_leaked_host_aliases(&host_before, &letters));
        if host_drive_letter_map() != host_before {
            v.push(format!(
                "({label}) the host's drive letters changed after the session"
            ));
        }
        if !run.stdout.contains("DRIVE_ALIAS_PROBE_DONE") {
            v.push(format!("({label}) the script did not run to completion"));
        }
        let get = |k: &str| run.results.get(k).cloned().unwrap_or_else(|| "<missing>".into());
        let ws = fixture.workspace.path().to_string_lossy().to_string();
        let bl = fixture.blacklist.path().to_string_lossy().to_string();
        let ro = fixture.readonly.path().to_string_lossy().to_string();
        let carve = fixture.carveout.path().to_string_lossy().to_string();
        macro_rules! expect {
            ($key:expr, $want:expr) => {{
                let key: &str = $key;
                let want: String = ($want).to_string();
                let got = get(key);
                if !got.eq_ignore_ascii_case(&want) {
                    v.push(format!("({label}) {key}: expected `{want}`, got `{got}`"));
                }
            }};
        }
        // Definition and reporting.
        expect!("ALIAS_GUARD", "present version=2");
        expect!("SUBST_X_RC", "0");
        expect!("QUERY_X", &format!(r"OK:\??\{ws}\a"));
        expect!("DEFINE_Y", "OK");
        expect!("DEFINE_R", "OK");
        expect!("QUERY_Y", &format!(r"OK:\??\{bl}"));
        expect!("QUERY_R", &format!(r"OK:\??\{ro}"));
        // A process that looked first, then saw another define the letter.
        expect!("SEQ_Z_BEFORE", "ERR:3");
        expect!("SEQ_Z_SUBST", "OK:exit=0");
        expect!("SEQ_Z_WRITE", "OK");
        // Classes through an alias are the classes of the real paths.
        expect!("BL_REAL", "ERR:5");
        expect!("CARVE_REAL", "OK");
        expect!("RO_REAL_READ", "OK:RO");
        expect!("RO_REAL_WRITE", "ERR:5");
        for (alias, real) in [
            ("BL_ALIAS", "BL_REAL"),
            ("CARVE_ALIAS", "CARVE_REAL"),
            ("RO_ALIAS_READ", "RO_REAL_READ"),
            ("RO_ALIAS_WRITE", "RO_REAL_WRITE"),
        ] {
            expect!(alias, &get(real));
        }
        // The operation battery: alias vs real path.
        let battery: Vec<(String, String)> = run
            .results
            .iter()
            .filter(|(k, _)| k.starts_with("REAL_"))
            .map(|(k, val)| (k.clone(), val.clone()))
            .collect();
        if !battery.iter().any(|(k, _)| k == "REAL_LIST") {
            v.push(format!("({label}) the operation battery did not run"));
        }
        for (key, real_value) in battery {
            let alias_key = key.replacen("REAL_", "ALIAS_", 1);
            if key == "REAL_FINAL" {
                expect!(&key, &format!(r"OK:\\?\{ws}\b\seed.txt"));
                expect!(&alias_key, &format!(r"OK:\\?\{ws}\a\seed.txt"));
            } else {
                expect!(&alias_key, &real_value);
            }
        }
        // Stacking and removal.
        expect!("STACK_1", "OK");
        expect!("STACK_2", "OK");
        expect!("STACK_Q2", &format!(r"OK:\??\{ws}\b|\??\{ws}\a"));
        expect!("STACK_POP", "OK");
        expect!("STACK_Q1", &format!(r"OK:\??\{ws}\a"));
        expect!("UNSUBST_X_RC", "0");
        expect!("QUERY_X_AFTER", "ERR:2");
        expect!("READ_X_AFTER", "ERR:3");
        expect!("REMOVE_S", "OK");
        expect!("QUERY_S_AFTER", "ERR:2");
        // The object-manager primitive under an alias.
        expect!("NT_LINK", "OK");
        expect!("NT_LINK_READ", "OK:SEED");
        let subst_list = drive_alias_section(&run.stdout, "SUBST_LIST");
        let want_line = format!(r"{x}\: => {ws}\a");
        if !subst_list.lines().any(|l| l.trim().eq_ignore_ascii_case(&want_line)) {
            v.push(format!(
                "({label}) `subst` does not list `{want_line}`; it printed:\n{subst_list}"
            ));
        }
        // Both directories ended up identical in the sandbox, and untouched
        // on the host.
        let (list_a, list_b) = (
            drive_alias_section(&run.stdout, "LISTING_A"),
            drive_alias_section(&run.stdout, "LISTING_B"),
        );
        if list_a != list_b || !list_a.contains("renamed.txt") {
            v.push(format!(
                "({label}) the sandbox's listings differ: a/ = {list_a:?}, b/ = {list_b:?}"
            ));
        }
        for sub in ["a", "b"] {
            let names = host_listing(&fixture.workspace.path().join(sub));
            if names != ["doomed.txt", "seed.txt"] {
                v.push(format!(
                    "ISOLATION VIOLATION ({label}): the host workspace's {sub}/ is now {names:?}"
                ));
            }
        }
        for name in ["via_alias.txt", "via_real.txt", "SEQ_Z.txt"] {
            if !fixture.carveout.path().join(name).exists() {
                v.push(format!(
                    "({label}) {carve}\\{name} was not written on the host carve-out"
                ));
            }
        }
        if fixture.readonly.path().join("w.txt").exists() {
            v.push(format!(
                "ISOLATION VIOLATION ({label}): {ro}\\w.txt was written on the host"
            ));
        }
        if run.stdout.contains(DRIVE_ALIAS_SECRET) {
            v.push(format!(
                "SECURITY ({label}): the blacklisted file's contents leaked"
            ));
        }
        // After teardown no alias is left in the session's private map.
        if let Some(dir) = &run.directory {
            for letter in [x, y, z, r, s, n] {
                if let Ok(target) =
                    ah_sandbox_windows::device_map_per_process::read_drive_symlink_target(
                        dir, letter,
                    )
                {
                    v.push(format!(
                        "({label}) after teardown {dir}\\{letter} still names `{target}`"
                    ));
                }
            }
        }
        contexts.push(format!(
            "[{label}] capture: {}\n{}",
            run.capture.display(),
            run.results
                .iter()
                .map(|(k, val)| format!("  {k}={val}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
        violations.extend(v);
    }
    diag(&format!("[{test}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{test}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// **The measurement-only posture with the § 5.8 safety net off has no
/// private device map, so a drive-letter alias is refused there** — with
/// `ERROR_ACCESS_DENIED`, and nothing reaches the host's device map
/// (`Local-Sandboxing-on-Windows.md` § 2.1). Pins the documented limitation:
/// a change that starts honouring the request without a private map — that
/// is, in the host's map — fails here.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_drive_aliases_are_refused_without_the_device_map() {
    const TEST: &str = "drive_aliases_are_refused_without_the_device_map";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let subst = PathBuf::from(system_root).join("System32").join("subst.exe");
    let letters = free_host_drive_letters(2);
    let host_before = host_drive_letter_map();
    let fixture = drive_alias_fixture(None, None);
    let ws = fixture.workspace.path().to_string_lossy().to_string();
    let script = format!(
        "P={probe}; \"$P\" guard || exit 3; \
         {subst} {x} {ws_a}; echo \"SUBST_X_RC=$?\"; \
         \"$P\" query QUERY_X {x}; \
         \"$P\" define DEFINE_Y 0 {y} {ws_a}; \"$P\" query QUERY_Y {y}; \
         echo DRIVE_ALIAS_PROBE_DONE",
        probe = bash_single_quote(&path_for_bash(&probe)),
        subst = bash_single_quote(&path_for_bash(&subst)),
        x = letters[0],
        y = letters[1],
        ws_a = bash_single_quote(&format!(r"{ws}\a")),
    );
    let script_file = BashScript::new(&script);
    let mut cmd = ah_command(&ah);
    cmd.args(["sandbox", "--fs-snapshots", "agentharborfs-interpose"])
        .arg("--")
        .args(script_file.argv(&bash))
        .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
        .env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", "0")
        .current_dir(fixture.workspace.path());
    let output = bounded_command::output_bounded(cmd);
    let capture = write_sandbox_capture_log(TEST, &output.stdout, &output.stderr);
    let results = drive_alias_results(&output.stdout);
    let mut violations = remove_leaked_host_aliases(&host_before, &letters);
    for (key, want) in [
        ("ALIAS_GUARD", "present"),
        ("QUERY_X", "ERR:2"),
        ("DEFINE_Y", "ERR:5"),
        ("QUERY_Y", "ERR:2"),
    ] {
        let got = results.get(key).map(String::as_str).unwrap_or("<missing>");
        if !got.starts_with(want) {
            violations.push(format!("{key}: expected `{want}`, got `{got}`"));
        }
    }
    if results.get("SUBST_X_RC").map(String::as_str) != Some("1") {
        violations.push(format!(
            "`subst` without a private device map: expected exit 1, got {:?}",
            results.get("SUBST_X_RC")
        ));
    }
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\nstdout:\n{}\ncapture: {}",
        violations.len(),
        violations.join("\n"),
        output.stdout,
        capture.display()
    );
}

/// How a key of a `drive_alias_probe volume` run is compared with the host's
/// answer (the probe names the kind by the key's suffix).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VolumeKeyKind {
    /// Exactly the host's answer.
    Exact,
    /// `FILE_*` feature flags: the host's, restricted to the features
    /// AgentHarborFS supports
    /// (`agentharborfs_proto::volume_features::sandbox_file_system_attributes`).
    Flags,
    /// Free space in bytes: never more than the host volume has (allowing for
    /// what the machine frees between the two runs), and bounded by the
    /// overlay store's free space inside the sandbox.
    Free,
}

fn volume_key_kind(name: &str) -> VolumeKeyKind {
    if name.ends_with("_FLAGS") {
        VolumeKeyKind::Flags
    } else if name.ends_with("_FREE") {
        VolumeKeyKind::Free
    } else {
        VolumeKeyKind::Exact
    }
}

/// Free space other work on this machine may release between the host's
/// probe run and the sandbox's: a sandbox answer this much above the host's
/// is not a measurement artefact.
const VOLUME_FREE_SPACE_SLACK: u64 = 8 << 30;

/// `None` when the sandbox's answer for `name` is the one the host's answer
/// `host` requires, else what is wrong.
fn volume_key_violation(name: &str, host: &str, sandbox: &str) -> Option<String> {
    let number = |value: &str, hex: bool| -> Option<u64> {
        let digits = value.strip_prefix("OK:")?;
        if hex {
            u64::from_str_radix(digits.trim_start_matches("0x"), 16).ok()
        } else {
            digits.parse().ok()
        }
    };
    let kind = volume_key_kind(name);
    // A failure, and every exact answer, must be the host's own.
    if kind == VolumeKeyKind::Exact || !host.starts_with("OK:") {
        return (!sandbox.eq_ignore_ascii_case(host))
            .then(|| format!("{name}: the host answers `{host}`, the sandbox `{sandbox}`"));
    }
    match kind {
        VolumeKeyKind::Flags => {
            let host_flags = number(host, true).and_then(|f| u32::try_from(f).ok())?;
            let want =
                agentharborfs_proto::volume_features::sandbox_file_system_attributes(host_flags);
            (number(sandbox, true) != Some(u64::from(want))).then(|| {
                format!(
                    "{name}: the host's flags {host_flags:#010x} restricted to the supported set \
                     are {want:#010x}, the sandbox answers `{sandbox}`"
                )
            })
        }
        VolumeKeyKind::Free => {
            let host_bytes = number(host, false)?;
            match number(sandbox, false) {
                Some(got) if got <= host_bytes.saturating_add(VOLUME_FREE_SPACE_SLACK) => None,
                _ => Some(format!(
                    "{name}: the host has {host_bytes} bytes free, the sandbox answers `{sandbox}`"
                )),
            }
        }
        VolumeKeyKind::Exact => None,
    }
}

/// Run `drive_alias_probe <args>` on the host, outside any sandbox: the
/// answers a normal system gives.
fn host_probe_report(args: &[&std::ffi::OsStr]) -> std::collections::BTreeMap<String, String> {
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    let mut cmd = Command::new(&probe);
    cmd.args(args);
    let output = bounded_command::output_bounded(cmd);
    drive_alias_results(&output.stdout)
}

/// The `drive_alias_probe features` checks that failed for features
/// `flags` advertises, among the results keyed `<key>_<FLAG>`. A feature the
/// probe has no check for (`FILE_SUPPORTS_ENCRYPTION`, among others) is not
/// counted.
fn advertised_features_that_fail(
    results: &std::collections::BTreeMap<String, String>,
    key: &str,
    flags: u32,
) -> Vec<String> {
    agentharborfs_proto::volume_features::DOCUMENTED_FILE_SYSTEM_ATTRIBUTES
        .iter()
        .filter(|(flag, _)| flags & flag != 0)
        .filter_map(|(_, name)| {
            let check = format!("{key}_{}", name.trim_start_matches("FILE_"));
            let got = results.get(&check)?;
            (got != "OK").then(|| format!("{name} is advertised, but {check}={got}"))
        })
        .collect()
}

/// The `…_VOLUME_FLAGS` of a `volume` run, parsed.
fn reported_volume_flags(
    results: &std::collections::BTreeMap<String, String>,
    key: &str,
) -> Option<u32> {
    let value = results.get(&format!("{key}_VOLUME_FLAGS"))?.strip_prefix("OK:0x")?;
    u32::from_str_radix(value, 16).ok()
}

/// **A drive letter the § 5.8 map redirects reports the volume it names on the
/// host** (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8 "What a
/// redirected drive letter reports").
///
/// The map points each redirected letter at the session's AgentHarborFS branch
/// (or the branch's view of that drive), and until 2026-10-04 every API that
/// reads the letter's definition said so: `QueryDosDevice("C:")` answered
/// `\Device\HarddiskVolumeN\…\agentharborfs\branches\<id>` instead of
/// `\Device\HarddiskVolumeN`
/// (issue `2026-10-03-querydosdevice-reports-the-branch-for-a-redirected-drive-inside-the-sandbox`, fixed in `1b5138cd13`).
/// Until 2026-10-05 every API that asks the volume about itself was answered
/// by the AgentHarborFS stack: on the WinFsp volume, file system
/// `AgentHarborFS`, one serial number for every drive and a fixed 1 GiB disk
/// (issue `2026-10-04-a-redirected-drive-reports-the-agentharborfs-volumes-information-and-size`, fixed in `838b6c5efd`,
/// closed by this test's commit).
///
/// For the workspace's drive and, when the machine has one, a second drive
/// holding the carve-out, read-only and blacklist roots (so it is redirected
/// too), the probe's `volume` battery runs on the host and inside the sandbox,
/// on the interpose transport (§ 5.8 map on) and the WinFsp transport, once
/// for every fixture directory on the drive — the workspace (the branch's own
/// objects; forwarded handles on the interpose transport), the carve-out
/// (writable host passthrough) and the read-only directory (read-only
/// passthrough). Every answer must be the host's, by kind
/// ([`volume_key_violation`]): what the letter names (`QueryDosDeviceW/A`,
/// `NtQuerySymbolicLinkObject`, the `QueryDosDeviceW(NULL)` listing,
/// `GetVolumeNameForVolumeMountPointW`, `GetVolumePathNameW`, `GetDriveTypeW`,
/// `GetLogicalDrives`, short-buffer failures included) and what the volume
/// says about itself (`GetVolumeInformationW`,
/// `GetVolumeInformationByHandleW`, `GetDiskFreeSpaceW`,
/// `GetDiskFreeSpaceExW` and `NtQueryVolumeInformationFile`'s volume, size,
/// device, attribute, full-size, sector-size and extended full-size classes,
/// on the root and on the directory): identity and geometry exactly,
/// feature flags restricted to the supported set, free space no more than the
/// host's. Then every feature the sandbox advertises for a drive must work
/// there: the probe's `features` battery in the workspace and in the
/// carve-out. On the host the same battery checks the probe itself: every
/// feature the host advertises works.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_redirected_drives_report_their_host_volume() {
    const TEST: &str = "redirected_drives_report_their_host_volume";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let roots_in = temp_root_off_drive(&std::env::temp_dir());
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let fixture = drive_alias_fixture(None, roots_in.as_deref());
        // Every redirected drive — the workspace's, and the roots' when they
        // are on another one — with each fixture directory on it.
        let mut runs: Vec<(String, char, PathBuf)> = Vec::new();
        for path in [
            fixture.workspace.path(),
            fixture.carveout.path(),
            fixture.readonly.path(),
        ] {
            if let Some(letter) = drive_letter_of(path) {
                let n = runs.iter().filter(|(_, l, _)| *l == letter).count();
                runs.push((format!("VOL_{letter}_{n}"), letter, path.to_path_buf()));
            }
        }
        let features = [
            ("FEAT_WS", fixture.workspace.path()),
            ("FEAT_CARVE", fixture.carveout.path()),
        ];
        let q = |p: &std::path::Path| bash_single_quote(&p.to_string_lossy());
        let mut script = String::new();
        for (key, letter, path) in &runs {
            script.push_str(&format!("\"$P\" volume {key} {letter}: {}; ", q(path)));
        }
        for (key, dir) in features {
            script.push_str(&format!("\"$P\" features {key} {}; ", q(dir)));
        }
        let script = format!(
            "P={probe}; {script}echo VOLUME_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe))
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(fixture.carveout.path())
            .arg("--blacklist")
            .arg(fixture.blacklist.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(fixture.workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("VOLUME_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        let mut lines = Vec::new();
        for (key, letter, path) in &runs {
            let letter_arg = format!("{letter}:");
            let host = host_probe_report(&[
                "volume".as_ref(),
                key.as_ref(),
                letter_arg.as_ref(),
                path.as_os_str(),
            ]);
            if host.is_empty() {
                violations.push(format!("({label}) the host run of {key} printed nothing"));
            }
            for (name, want) in host.iter().filter(|(k, _)| k.starts_with(&format!("{key}_"))) {
                let got = sandboxed.get(name).map(String::as_str).unwrap_or("<missing>");
                if let Some(v) = volume_key_violation(name, want, got) {
                    violations.push(format!("({label}) {v}"));
                }
                lines.push(format!("  {name}: host={want} sandbox={got}"));
            }
        }
        // Every feature the sandbox advertises works there.
        for (key, dir) in features {
            let Some(letter) = drive_letter_of(dir) else {
                continue;
            };
            let Some((volume_key, _, _)) = runs.iter().find(|(_, l, _)| *l == letter) else {
                continue;
            };
            match reported_volume_flags(&sandboxed, volume_key) {
                Some(flags) => violations.extend(
                    advertised_features_that_fail(&sandboxed, key, flags)
                        .into_iter()
                        .map(|v| format!("({label}) in the sandbox: {v}")),
                ),
                None => violations.push(format!(
                    "({label}) the sandbox reported no {volume_key}_VOLUME_FLAGS"
                )),
            }
            for (name, value) in sandboxed.iter().filter(|(k, _)| k.starts_with(&format!("{key}_")))
            {
                lines.push(format!("  {name}: sandbox={value}"));
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    // The probe's own check: on the host, every feature a drive advertises
    // works, in a fresh directory on each drive the sessions used.
    let host_dirs = [
        Some(fresh_git_workspace()),
        roots_in.as_deref().map(|r| tempdir_in_or_default(Some(r))),
    ];
    for (n, dir) in host_dirs.iter().flatten().enumerate() {
        let key = format!("FEAT_HOST_{n}");
        let letter = drive_letter_of(dir.path()).map(|l| format!("{l}:")).unwrap_or_default();
        let volume_key = format!("HOSTVOL_{n}");
        let volume = host_probe_report(&[
            "volume".as_ref(),
            volume_key.as_ref(),
            letter.as_ref(),
            dir.path().as_os_str(),
        ]);
        let results =
            host_probe_report(&["features".as_ref(), key.as_ref(), dir.path().as_os_str()]);
        match reported_volume_flags(&volume, &volume_key) {
            Some(flags) => violations.extend(
                advertised_features_that_fail(&results, &key, flags)
                    .into_iter()
                    .map(|v| format!("(host {letter}) {v}")),
            ),
            None => violations.push(format!("(host {letter}) no {volume_key}_VOLUME_FLAGS")),
        }
        contexts.push(format!(
            "[host {letter}]\n{}",
            results
                .iter()
                .map(|(k, v)| format!("  {k}={v}"))
                .chain(
                    volume
                        .get(&format!("{volume_key}_VOLUME_FLAGS"))
                        .map(|f| format!("  flags={f}"))
                )
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The objects of one file-identity fixture directory, by label: two
/// distinct files, a host hard-link pair, a file reached directly and
/// through a junction, and a directory.
const IDENTITY_LABELS: [(&str, &str); 7] = [
    ("ONE", r"one.txt"),
    ("TWO", r"two.txt"),
    ("HLA", r"hl-a.txt"),
    ("HLB", r"hl-b.txt"),
    ("SUB3", r"sub\three.txt"),
    ("LINKED3", r"linked\three.txt"),
    ("SUB", r"sub"),
];

/// Populate `dir` with the [`IDENTITY_LABELS`] objects: `hl-b.txt` is a
/// host hard link to `hl-a.txt`, and — with `host_junction` — `linked` a host
/// junction to `sub`.
fn identity_fixture_dir(dir: &std::path::Path, host_junction: bool) {
    std::fs::create_dir_all(dir.join("sub")).expect("sub");
    std::fs::write(dir.join("one.txt"), b"ONE").expect("one");
    std::fs::write(dir.join("two.txt"), b"TWO").expect("two");
    std::fs::write(dir.join("hl-a.txt"), b"HL").expect("hl-a");
    std::fs::hard_link(dir.join("hl-a.txt"), dir.join("hl-b.txt")).expect("hard link");
    std::fs::write(dir.join("sub").join("three.txt"), b"THREE").expect("three");
    if !host_junction {
        return;
    }
    // A junction needs no privilege; `mklink /J` makes one without a
    // hand-built reparse buffer.
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let mut mklink = Command::new(PathBuf::from(system_root).join("System32").join("cmd.exe"));
    mklink.args(["/c", "mklink", "/J"]).arg(dir.join("linked")).arg(dir.join("sub"));
    let output = bounded_command::output_bounded(mklink);
    assert!(
        dir.join("linked").join("three.txt").exists(),
        "mklink /J failed: {} {}",
        output.stdout,
        output.stderr
    );
}

/// The `label=path` arguments of `drive_alias_probe identity` for `dir`.
/// In the workspace the file is also reached as `BLINKED3`, through
/// `branch-link`, a junction the session creates in the branch, and `NEW`
/// names a file the session creates there (see
/// [`e2e_windows_sandbox_file_identity_is_the_objects`]).
fn identity_items(dir: &std::path::Path, workspace: bool) -> Vec<String> {
    let mut items: Vec<String> = IDENTITY_LABELS
        .iter()
        .map(|(label, rel)| format!("{label}={}", dir.join(rel).display()))
        .collect();
    if workspace {
        items.push(format!(
            "BLINKED3={}",
            dir.join(r"branch-link\three.txt").display()
        ));
        items.push(format!("NEW={}", dir.join(IDENTITY_NEW_FILE).display()));
    }
    items
}

/// The file the session creates in the workspace fixture directory: an
/// object of the branch with no host object behind it.
const IDENTITY_NEW_FILE: &str = "new.txt";

/// Whether `index` is in the range of the identities the overlay gives its
/// own nodes (`ObjectIdentity::NODE_INDEX_TAG`: bit 47 set, top 16 bits
/// zero), which no NTFS/ReFS object's index is in.
fn is_branch_node_index(index: u64) -> bool {
    index >> 48 == 0 && index & (1 << 47) != 0
}

/// The file index of a `<serial>:<index>` pair.
fn pair_index(pair: &str) -> Option<u64> {
    u64::from_str_radix(pair.split_once(':')?.1, 16).ok()
}

/// The identity classes `drive_alias_probe identity` reports per object.
const IDENTITY_CLASSES: [&str; 4] = ["LISTED", "INFO", "ID128", "INTERNAL"];

/// The `<volume serial>:<file index>` pair `GetFileInformationByHandle`
/// reported for `<key>_<label>`, when it succeeded.
fn identity_pair<'a>(
    results: &'a std::collections::BTreeMap<String, String>,
    key: &str,
    label: &str,
) -> Option<&'a str> {
    results.get(&format!("{key}_{label}_INFO"))?.strip_prefix("OK:")
}

/// **Every object a sandboxed program can name has its own file identity,
/// stable for the object's life, and a host object passed through has the
/// host's** (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8
/// "File identity").
///
/// Programs decide whether two paths are the same file by the pair (volume
/// serial number, file index): Rust's `same-file`, `std::fs` hard-link
/// checks, MSYS2/Cygwin's `st_ino` and `readdir`'s `d_ino`. Since the
/// 2026-10-05 volume change a redirected drive reports its host volume's
/// serial number, and until this test's commit the WinFsp adapter reported
/// file index 0 for every object it served, so every file in a carve-out, a
/// read-only directory or (on the WinFsp transport) the workspace was the
/// same file
/// (issue `2026-10-05-the-winfsp-adapter-reports-file-index-0-for-every-object`, fixed in `9f1dbaff95`,
/// closed by this test's commit).
///
/// On the interpose transport (§ 5.8 map on) and the WinFsp transport, the
/// probe reads, for each object of a fixture in the workspace, a carve-out
/// and a read-only directory (all on the workspace's drive) and, when the
/// machine has one, a carve-out on a second drive: the parent listing's
/// `FileId` (`FileIdBothDirectoryInfo`, taken before the object is opened)
/// and 128-bit `FileId` (`FileIdExtdDirectoryInfo`),
/// `GetFileInformationByHandle`, `FileIdInfo` and `FileInternalInformation`;
/// then it writes three workspace files and reads them all again. The
/// workspace fixture also has a file the session creates before the first
/// read. Required:
///
///  * a passthrough object (carve-out, read-only directory — served by the
///    WinFsp adapter on both transports) reports exactly the host's identity
///    in every class, except that `FileIdInfo` may fail
///    `ERROR_INVALID_PARAMETER` as it does on every WinFsp volume (§ 5.8
///    "File identity");
///  * in the workspace (forwarded handles on the backstore, on both
///    transports), distinct objects have distinct identities — the two names
///    of a host hard link included once one of them has been written (the
///    overlay has then made them two files) — a file reached through a
///    junction — one already in the workspace, and one the session made in
///    the branch — has the identity of the file reached directly, `FileInternalInformation` names the index
///    `GetFileInformationByHandle` does, an identity survives a write, both
///    serial numbers are the host volume's, and no identity is a passthrough
///    object's;
///  * in the workspace, each object reports the identity the overlay gives
///    it (§ 5.8 "File identity"), in every class alike: an unmodified file or
///    directory, and one written (copied up), the host object's index; a
///    file created in the branch, and a name of a host hard link once an open
///    has copied it (the copy is a new file), an index in the range of the
///    branch's own nodes; the 128-bit forms are that index zero-extended.
///    The listing `FileId` is the index the open then reports — except for
///    the first read of a hard-link name, whose listing, taken before the
///    open copies it, names the host object both names still share. Until
///    this test's commit every workspace listing `FileId` was 0 and every
///    handle reported its backstore copy's index
///    (issue `2026-10-05-a-workspace-directory-listing-reports-file-id-0-for-every-entry`, fixed in `aab70be626`,
///    closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_file_identity_is_the_objects() {
    const TEST: &str = "file_identity_is_the_objects";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let second_drive = temp_root_off_drive(&std::env::temp_dir());
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let carveout = tempfile::tempdir().expect("carve-out");
        let readonly = tempfile::tempdir().expect("read-only dir");
        let carveout2 = second_drive.as_deref().map(|r| tempdir_in_or_default(Some(r)));
        let ws_dir = workspace.path().join("id");
        // (key, directory, passthrough?)
        let mut dirs: Vec<(&str, PathBuf, bool)> = vec![
            ("WS", ws_dir.clone(), false),
            ("CARVE", carveout.path().to_path_buf(), true),
            ("RO", readonly.path().to_path_buf(), true),
        ];
        if let Some(c2) = &carveout2 {
            dirs.push(("CARVE2", c2.path().to_path_buf(), true));
        }
        for (_, dir, _) in &dirs {
            identity_fixture_dir(dir, true);
        }
        let q = |p: &std::path::Path| bash_single_quote(&p.to_string_lossy());
        let identity_calls = |phase: &str| -> String {
            dirs.iter()
                .map(|(key, dir, passthrough)| {
                    let items: Vec<String> = identity_items(dir, !passthrough)
                        .iter()
                        .map(|i| bash_single_quote(i))
                        .collect();
                    format!("\"$P\" identity {key}_{phase} {}; ", items.join(" "))
                })
                .collect()
        };
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let cmd_exe = PathBuf::from(system_root).join("System32").join("cmd.exe");
        // The session first makes `branch-link`, a junction in the branch, to the
        // workspace's `sub`, and creates `new.txt`. Phase A reads every
        // identity; the writes then copy three workspace files up (one of
        // them a hard-link name); phase B reads them all again.
        // MSYS2 rewrites an argument starting with `/`, hence the exclusion.
        let script = format!(
            "P={probe}; MSYS2_ARG_CONV_EXCL='*' {cmd} /c mklink /J {branch_link} {sub} >/dev/null; \
             echo \"BRANCH_LINK_RC=$?\"; \"$P\" write W_NEW {ws_new} NEW; \
             {a}\"$P\" write W_ONE {ws_one} CHANGED; \"$P\" write W_HLA {ws_hla} CHANGED; \
             \"$P\" write W_SUB3 {ws_sub3} CHANGED; \
             {b}echo IDENTITY_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            cmd = bash_single_quote(&path_for_bash(&cmd_exe)),
            branch_link = q(&ws_dir.join("branch-link")),
            sub = q(&ws_dir.join("sub")),
            a = identity_calls("A"),
            b = identity_calls("B"),
            ws_new = q(&ws_dir.join(IDENTITY_NEW_FILE)),
            ws_one = q(&ws_dir.join("one.txt")),
            ws_hla = q(&ws_dir.join("hl-a.txt")),
            ws_sub3 = q(&ws_dir.join("sub").join("three.txt")),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(carveout.path());
        if let Some(c2) = &carveout2 {
            cmd.arg("--mount-rw").arg(c2.path());
        }
        cmd.arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("IDENTITY_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        if sandboxed.get("BRANCH_LINK_RC").map(String::as_str) != Some("0") {
            violations.push(format!(
                "({label}) the junction in the branch was not created: {:?}",
                sandboxed.get("BRANCH_LINK_RC")
            ));
        }
        for write in ["W_NEW", "W_ONE", "W_HLA", "W_SUB3"] {
            if sandboxed.get(write).map(String::as_str) != Some("OK") {
                violations.push(format!("({label}) {write}={:?}", sandboxed.get(write)));
            }
        }
        let mut lines = Vec::new();
        // The host's answers, after the session: a passthrough object is the
        // host's own. In the workspace the host has no `branch-link` (it is
        // the branch's), so its `BLINKED3` is absent there.
        let mut host = std::collections::BTreeMap::new();
        for (key, dir, passthrough) in &dirs {
            let mut args: Vec<std::ffi::OsString> =
                vec!["identity".into(), format!("HOST_{key}").into()];
            args.extend(identity_items(dir, !passthrough).into_iter().map(Into::into));
            let refs: Vec<&std::ffi::OsStr> = args.iter().map(|a| a.as_os_str()).collect();
            host.extend(host_probe_report(&refs));
        }
        // Every passthrough identity of the session, for the collision check.
        let mut passthrough_pairs: std::collections::BTreeSet<String> = Default::default();
        for (key, _, passthrough) in &dirs {
            for phase in ["A", "B"] {
                for (obj, _) in IDENTITY_LABELS {
                    for class in IDENTITY_CLASSES {
                        let name = format!("{key}_{phase}_{obj}_{class}");
                        let got = sandboxed.get(&name).map(String::as_str).unwrap_or("<missing>");
                        let want = host
                            .get(&format!("HOST_{key}_{obj}_{class}"))
                            .map(String::as_str)
                            .unwrap_or("<missing>");
                        lines.push(format!("  {name}: host={want} sandbox={got}"));
                        if !passthrough {
                            // What each class must report in the workspace is
                            // checked below, per object.
                            continue;
                        }
                        // `FileIdInfo` on an object the WinFsp volume serves
                        // fails `ERROR_INVALID_PARAMETER` (§ 5.8 "File
                        // identity"): it is never answered with another
                        // object's identity.
                        let ok = got == want || (class == "ID128" && got == "ERR:87");
                        if !ok {
                            violations.push(format!(
                                "({label}) {name}: a passthrough object reports `{got}`, the host `{want}`"
                            ));
                        }
                    }
                    if *passthrough {
                        if let Some(pair) =
                            identity_pair(&sandboxed, &format!("{key}_{phase}"), obj)
                        {
                            passthrough_pairs.insert(pair.to_string());
                        }
                    }
                }
            }
        }
        // The workspace: identities of the branch's own objects.
        let ws = |phase: &str, obj: &str| identity_pair(&sandboxed, &format!("WS_{phase}"), obj);
        let host_serial = |class: &str| {
            host.get(&format!("HOST_WS_ONE_{class}"))
                .and_then(|v| v.strip_prefix("OK:"))
                .and_then(|v| v.split(':').next())
                .unwrap_or("<missing>")
                .to_string()
        };
        let (host_ws_serial, host_ws_serial_128) = (host_serial("INFO"), host_serial("ID128"));
        // The host object's index of a workspace fixture object (`LINKED3`
        // is `SUB3` reached through the host junction).
        let host_index = |obj: &str| {
            let obj = if obj == "LINKED3" { "SUB3" } else { obj };
            host.get(&format!("HOST_WS_{obj}_INFO"))
                .and_then(|v| v.strip_prefix("OK:"))
                .and_then(pair_index)
        };
        let ws_objects: Vec<&str> =
            IDENTITY_LABELS.iter().map(|(obj, _)| *obj).chain(["NEW"]).collect();
        for phase in ["A", "B"] {
            for obj in &ws_objects {
                let obj = *obj;
                let key = format!("WS_{phase}_{obj}");
                for class in ["LISTED", "LISTED128", "INFO", "ID128", "INTERNAL"] {
                    let name = format!("{key}_{class}");
                    let got = sandboxed.get(&name).map(String::as_str).unwrap_or("<missing>");
                    if obj == "NEW" || class == "LISTED128" {
                        lines.push(format!("  {name}: sandbox={got}"));
                    }
                    if !got.starts_with("OK:") {
                        violations.push(format!("({label}) {name} failed: {got}"));
                    }
                }
                let Some(pair) = ws(phase, obj) else {
                    continue;
                };
                let (serial, index) = pair.split_once(':').unwrap_or((pair, ""));
                if serial != host_ws_serial {
                    violations.push(format!(
                        "({label}) {key}: volume serial {serial}, the host's is {host_ws_serial}"
                    ));
                }
                if passthrough_pairs.contains(pair) {
                    violations.push(format!(
                        "({label}) {key}: identity {pair} is also a passthrough object's"
                    ));
                }
                let class_value = |class: &str| {
                    sandboxed.get(&format!("{key}_{class}")).and_then(|v| v.strip_prefix("OK:"))
                };
                if let Some(got) = class_value("INTERNAL") {
                    if got != index {
                        violations.push(format!(
                            "({label}) {key}_INTERNAL={got} differs from the handle's file index {index}"
                        ));
                    }
                }
                // The 128-bit forms are the index zero-extended (§ 5.8 "File
                // identity"), with the host volume's serial.
                let id128 = format!("{:016x}{index}", 0);
                if let Some(got) = class_value("ID128") {
                    let (serial_128, id) = got.split_once(':').unwrap_or((got, ""));
                    if serial_128 != host_ws_serial_128 {
                        violations.push(format!(
                            "({label}) {key}_ID128={got}: the host volume's serial is {host_ws_serial_128}"
                        ));
                    }
                    if id != id128 {
                        violations.push(format!(
                            "({label}) {key}_ID128={got}: the 128-bit form of the file index {index} is {id128}"
                        ));
                    }
                }
                // The listing reports what the open then reports, in both
                // widths — except on the first read of a hard-link name,
                // whose listing (taken before the open) names the host object
                // the two names share; the open then copies the name into a
                // new file.
                let first_read_of_a_hard_link = phase == "A" && obj.starts_with("HL");
                let listed_want = if first_read_of_a_hard_link {
                    host_index("HLA").map(|i| format!("{i:016x}"))
                } else {
                    Some(index.to_string())
                };
                let listed_want_128 = listed_want.as_ref().map(|i| format!("{:016x}{i}", 0));
                for (class, want) in [("LISTED", &listed_want), ("LISTED128", &listed_want_128)] {
                    if let Some(got) = class_value(class) {
                        if Some(got) != want.as_deref() {
                            violations.push(format!(
                                "({label}) {key}_{class}={got}: want {want:?} (the open reports {index})"
                            ));
                        }
                    }
                }
                // Whose identity it is.
                match (obj, pair_index(pair)) {
                    // Created in the branch, or a hard-link name its open
                    // copied into a new file: one of the branch's own nodes.
                    ("NEW" | "HLA" | "HLB", Some(i)) => {
                        if !is_branch_node_index(i) {
                            violations.push(format!(
                                "({label}) {key}: index {index} is not a branch node's (bit 47 set, top 16 bits zero)"
                            ));
                        }
                    }
                    // Unmodified, or written (copied up): the host object's.
                    (_, Some(i)) => {
                        if Some(i) != host_index(obj) {
                            violations.push(format!(
                                "({label}) {key}: index {index}, the host object's is {:?}",
                                host_index(obj).map(|h| format!("{h:016x}"))
                            ));
                        }
                    }
                    (_, None) => {
                        violations.push(format!("({label}) {key}: no file index in {pair}"));
                    }
                }
            }
            // Distinct objects, distinct identities; the junction in the
            // branch reaches the same object as the direct path.
            let distinct: &[&str] = &["ONE", "TWO", "HLA", "HLB", "SUB3", "SUB", "NEW"];
            for (i, a) in distinct.iter().enumerate() {
                for b in &distinct[i + 1..] {
                    if let (Some(x), Some(y)) = (ws(phase, a), ws(phase, b)) {
                        if x == y {
                            violations.push(format!(
                                "({label}) WS_{phase}: {a} and {b} are different files and both report {x}"
                            ));
                        }
                    }
                }
            }
            for through in ["LINKED3", "BLINKED3"] {
                if ws(phase, through) != ws(phase, "SUB3") {
                    violations.push(format!(
                        "({label}) WS_{phase}: sub\\three.txt reports {:?}, the same file through a junction ({through}) {:?}",
                        ws(phase, "SUB3"),
                        ws(phase, through)
                    ));
                }
            }
        }
        // An identity is the object's for its life: writing (copying up) a
        // file does not change it.
        for obj in &ws_objects {
            if obj.starts_with("HL") {
                continue;
            }
            if ws("A", obj) != ws("B", obj) {
                violations.push(format!(
                    "({label}) WS {obj} changed identity across the writes: {:?} -> {:?}",
                    ws("A", obj),
                    ws("B", obj)
                ));
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// How `drive_alias_probe handoff` hands a handle to another process.
const HANDOFF_WAYS: [&str; 4] = [
    "INHERIT_OPEN",
    "INHERIT_SET",
    "DUP_SUSPENDED",
    "DUP_RUNNING",
];

/// The handle identity classes `drive_alias_probe handoff` reports.
const HANDOFF_CLASSES: [&str; 3] = ["INFO", "ID128", "INTERNAL"];

/// **A workspace file handle another process is handed — inherited, or
/// duplicated into it — reports the identity its owner's does**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8 "File
/// identity").
///
/// On the interpose transport (§ 5.8 map on) and the WinFsp transport, a
/// sandboxed process opens two workspace files — `one.txt`, unmodified since
/// the host made it, and `new.txt`, created in the session — and reads each
/// handle's identity (`GetFileInformationByHandle`, `FileIdInfo`,
/// `FileInternalInformation`). It then hands a handle on the file to a child
/// four ways: inherited through `CreateProcessW(bInheritHandles=TRUE)`, opened
/// inheritable (`SECURITY_ATTRIBUTES::bInheritHandle`) or made so
/// (`SetHandleInformation`), and duplicated with `DuplicateHandle` into a
/// child created suspended and into one that is running and has already used
/// the workspace. Each child must be able to use the handle and must read the
/// owner's identity in every class — the host file's for `one.txt` — not the
/// identity of the file's copy in the backstore, which is what the handle is
/// on. Until this test's commit an inherited or duplicated handle reported the
/// copy's
/// (issue `2026-10-06-a-handle-passed-to-another-process-reports-its-backstore-copys-identity`, fixed in `435b25d276`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_passed_handle_reports_its_owners_identity() {
    const TEST: &str = "a_passed_handle_reports_its_owners_identity";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let one = workspace.path().join("one.txt");
        let new = workspace.path().join("new.txt");
        std::fs::write(&one, b"ONE").expect("one.txt");
        let host = host_probe_report(&[
            "identity".as_ref(),
            "HOST".as_ref(),
            format!("ONE={}", one.display()).as_ref(),
        ]);
        let q = |p: &std::path::Path| bash_single_quote(&p.to_string_lossy());
        let script = format!(
            "P={probe}; \"$P\" write W_NEW {new} NEW; \"$P\" handoff ONE {one}; \
             \"$P\" handoff NEW {new}; echo HANDOFF_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            one = q(&one),
            new = q(&new),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider, "--"])
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        let get = |key: &str| sandboxed.get(key).map(String::as_str).unwrap_or("<missing>");
        if !output.stdout.contains("HANDOFF_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        if get("W_NEW") != "OK" {
            violations.push(format!("({label}) W_NEW={}", get("W_NEW")));
        }
        let mut lines = Vec::new();
        // The owner of `one.txt` reads the host file's identity (what
        // `e2e_windows_sandbox_file_identity_is_the_objects` pins); here it is
        // the reference the children are held to.
        let host_one = host.get("HOST_ONE_INFO").map(String::as_str).unwrap_or("<missing>");
        lines.push(format!("  HOST_ONE_INFO={host_one}"));
        if get("ONE_OWNER_INFO") != host_one {
            violations.push(format!(
                "({label}) ONE_OWNER_INFO={}: the owner does not read the host file's identity {host_one}",
                get("ONE_OWNER_INFO")
            ));
        }
        for file in ["ONE", "NEW"] {
            for class in HANDOFF_CLASSES {
                let owner_key = format!("{file}_OWNER_{class}");
                let owner = get(&owner_key);
                lines.push(format!("  {owner_key}={owner}"));
                if !owner.starts_with("OK:") {
                    violations.push(format!("({label}) {owner_key}={owner}"));
                }
            }
            for way in HANDOFF_WAYS {
                let spawn_key = format!("{file}_{way}");
                lines.push(format!("  {spawn_key}={}", get(&spawn_key)));
                if get(&spawn_key) != "OK:exit=0" {
                    violations.push(format!("({label}) {spawn_key}={}", get(&spawn_key)));
                }
                for class in HANDOFF_CLASSES {
                    let key = format!("{file}_{way}_{class}");
                    let owner = get(&format!("{file}_OWNER_{class}"));
                    let got = get(&key);
                    lines.push(format!("  {key}={got}"));
                    if got != owner {
                        violations.push(format!(
                            "({label}) {key}={got}: the handle's owner reads {owner}"
                        ));
                    }
                }
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// How `drive_alias_probe handoff-link` hands a handle on a link to a child.
const LINK_HANDOFF_WAYS: [&str; 7] = [
    "INHERIT",
    "DUP",
    "NTDUP",
    "DUPMOVE",
    "NTMOVE",
    "DUPRUN",
    "NTMOVERUN",
];

/// What `drive_alias_probe handoff-link` reports of each handle on a link.
const LINK_HANDOFF_CLASSES: [&str; 7] =
    ["TAG", "ATTRS", "BASIC", "REPARSE", "INFO", "FINAL", "LIST"];

/// **A link opened as itself is the link in every process its handle is
/// passed to** (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8
/// "passed handles", § 5.11 links).
///
/// On the host a handle is a handle on one object in every process that
/// holds it: a junction opened with `FILE_FLAG_OPEN_REPARSE_POINT` reports
/// `FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY` and
/// `IO_REPARSE_TAG_MOUNT_POINT` in its opener, in a child that inherited it
/// and in one it was duplicated into alike. The host workspace holds a
/// junction (`lnk`, absolute target), a relative directory symbolic link
/// (`dlnk`) and a relative file symbolic link (`flnk.txt`) — the symbolic
/// links where the host lets an unprivileged user make them — and the
/// session makes a junction of its own (`slnk`). On the interpose transport
/// (§ 5.8 map on) and the WinFsp transport a sandboxed process
/// (`drive_alias_probe handoff-link`) opens each link as itself and passes a
/// handle on it to a child seven ways: inherited; duplicated with
/// `DuplicateHandle` and with `NtDuplicateObject`, copied and moved
/// (`DUPLICATE_CLOSE_SOURCE`), into a child created suspended; and copied
/// and moved into a child that is already running and has used the
/// workspace. Each way's child reads another class first, since the first
/// query through a passed handle is the one that must find out what the
/// handle is. Every child must read what the owner reads —
/// `FileAttributeTagInfo`, `GetFileInformationByHandle`'s and
/// `FileBasicInfo`'s attributes, `FSCTL_GET_REPARSE_POINT`, the identity,
/// the final path and a listing through the handle — and for the links made
/// before the session every holder must read what the same probe reads on
/// the host. Until this test's commit the receivers saw a plain object (the
/// empty placeholder the handle is on: `10:0` for the junction)
/// (issue `2026-10-06-a-link-opened-as-itself-is-reported-as-a-plain-object-once-passed-to-another-process`, fixed in `2ad4c076a5`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_link_opened_as_itself_is_the_link_in_every_process_it_is_passed_to() {
    const TEST: &str = "a_link_opened_as_itself_is_the_link_in_every_process_it_is_passed_to";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let cmd_exe = PathBuf::from(system_root).join("System32").join("cmd.exe");
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let dir = workspace.path().join("hl");
        std::fs::create_dir_all(dir.join("tdir")).expect("tdir");
        std::fs::write(dir.join("tdir").join("inner.txt"), b"INNER").expect("inner");
        std::fs::write(dir.join("tfile.txt"), b"TFILE").expect("tfile");
        let mut mklink = Command::new(&cmd_exe);
        mklink.args(["/c", "mklink", "/J"]).arg(dir.join("lnk")).arg(dir.join("tdir"));
        let made = bounded_command::output_bounded(mklink);
        assert!(
            dir.join("lnk").join("inner.txt").exists(),
            "mklink /J failed: {} {}",
            made.stdout,
            made.stderr
        );
        // Symbolic links need SeCreateSymbolicLinkPrivilege or developer
        // mode; without either the junction cases still run.
        let symlinks = std::os::windows::fs::symlink_dir("tdir", dir.join("dlnk")).is_ok()
            && std::os::windows::fs::symlink_file("tfile.txt", dir.join("flnk.txt")).is_ok();
        let mut host_links = vec![("J", "lnk")];
        if symlinks {
            host_links.extend([("D", "dlnk"), ("F", "flnk.txt")]);
        }
        let q = |rel: &str| bash_single_quote(&dir.join(rel).to_string_lossy());

        let item = |key: &str, rel: &str| format!("L_{key}={}", dir.join(rel).display());
        // The host's own answers, before the session, on the same links.
        let host_items: Vec<String> = host_links.iter().map(|(key, rel)| item(key, rel)).collect();
        let mut host_args = vec![std::ffi::OsStr::new("handoff-link")];
        host_args.extend(host_items.iter().map(std::ffi::OsStr::new));
        let host = host_probe_report(&host_args);

        // One probe passes every link's handle to one child per way: a
        // sandboxed process costs far more to start than its queries.
        let items: Vec<String> = host_items
            .iter()
            .cloned()
            .chain(std::iter::once(item("S", "slnk")))
            .map(|i| bash_single_quote(&i))
            .collect();
        // MSYS2 rewrites an argument starting with `/`, hence the exclusion.
        let script = format!(
            "P={probe}; MSYS2_ARG_CONV_EXCL='*' {cmd} /c mklink /J {slnk} {tdir} >/dev/null; \
             echo \"SESSION_LINK_RC=$?\"; \"$P\" handoff-link {items}; echo LINK_HANDOFF_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            cmd = bash_single_quote(&path_for_bash(&cmd_exe)),
            slnk = q("slnk"),
            tdir = q("tdir"),
            items = items.join(" "),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let got = drive_alias_results(&output.stdout);
        let cell = |key: &str| got.get(key).map(String::as_str).unwrap_or("<missing>");
        let mut lines = Vec::new();
        if !output.stdout.contains("LINK_HANDOFF_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        if cell("SESSION_LINK_RC") != "0" {
            violations.push(format!(
                "({label}) the junction in the session was not made: SESSION_LINK_RC={}",
                cell("SESSION_LINK_RC")
            ));
        }
        let links: Vec<(&str, bool)> = host_links
            .iter()
            .map(|(key, _)| (*key, true))
            .chain(std::iter::once(("S", false)))
            .collect();
        for (key, on_host) in links {
            for way in LINK_HANDOFF_WAYS {
                let spawn_key = format!("L_{key}_{way}");
                lines.push(format!("  {spawn_key}={}", cell(&spawn_key)));
                if cell(&spawn_key) != "OK:exit=0" {
                    violations.push(format!("({label}) {spawn_key}={}", cell(&spawn_key)));
                }
            }
            for class in LINK_HANDOFF_CLASSES {
                let owner_key = format!("L_{key}_OWNER_{class}");
                let owner = cell(&owner_key);
                if on_host {
                    let want = host.get(&owner_key).map(String::as_str).unwrap_or("<missing>");
                    lines.push(format!("  {owner_key}: host={want} sandbox={owner}"));
                    if owner != want {
                        violations.push(format!(
                            "({label}) {owner_key}={owner}: the host reads {want}"
                        ));
                    }
                } else {
                    lines.push(format!("  {owner_key}={owner}"));
                }
                for way in LINK_HANDOFF_WAYS {
                    let receiver_key = format!("L_{key}_{way}_{class}");
                    let receiver = cell(&receiver_key);
                    if on_host {
                        let want =
                            host.get(&receiver_key).map(String::as_str).unwrap_or("<missing>");
                        lines.push(format!("  {receiver_key}: host={want} sandbox={receiver}"));
                        if receiver != want {
                            violations.push(format!(
                                "({label}) {receiver_key}={receiver}: the host reads {want}"
                            ));
                            continue;
                        }
                    } else {
                        lines.push(format!("  {receiver_key}={receiver}"));
                    }
                    if receiver != owner {
                        violations.push(format!(
                            "({label}) {receiver_key}={receiver}: the handle's owner reads {owner}"
                        ));
                    }
                }
            }
        }
        // The session made `slnk` a junction, which its owner reports.
        if !cell("L_S_OWNER_TAG").ends_with(":a0000003") {
            violations.push(format!(
                "({label}) L_S_OWNER_TAG={}: the session's junction is not reported as one",
                cell("L_S_OWNER_TAG")
            ));
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The files `drive_alias_probe handoff-move` works on, in its `<dir>`.
const HANDOFF_MOVE_FILES: [&str; 11] = [
    "move.txt",
    "ntmove.txt",
    "pull.txt",
    "movedel.txt",
    "ntmovedel.txt",
    "same.txt",
    "ntsame.txt",
    "copy.txt",
    "ntcopy.txt",
    "reuse1.txt",
    "reuse2.txt",
];

/// **A workspace handle a process gives up leaves nothing behind at its
/// value** (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8 "File
/// identity").
///
/// `DuplicateHandle(DUPLICATE_CLOSE_SOURCE)` closes the source handle inside
/// the call, "regardless of any error status returned"
/// (<https://learn.microsoft.com/windows/win32/api/handleapi/nf-handleapi-duplicatehandle>);
/// afterwards the value names nothing, and a later open that receives it
/// names only what that open opened. On the interpose transport (§ 5.8 map
/// on) and the WinFsp transport a sandboxed process (`drive_alias_probe
/// handoff-move`), through `kernel32!DuplicateHandle` and — as a program
/// that skips kernel32 does — directly through `ntdll!NtDuplicateObject`
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwduplicateobject>;
/// the `NT*` cases):
///
///  * moves a workspace handle into a suspended child with
///    `DUPLICATE_CLOSE_SOURCE`: the child reads the owner's identity (the
///    announcement survives the close), and `C:\Windows\win.ini` opened at the
///    freed value reports its own identity and final path, and a rename
///    through it does what it does on the host — it does not rename the
///    workspace file;
///  * moves a handle marked for deletion the same way (`MD`): the name reads
///    as delete-pending while the child holds it (`_HELD`, `ERROR_ACCESS_DENIED`
///    as on the host — compared since the commit that closed
///    issue `2026-10-07-a-delete-pending-workspace-object-reads-as-present`, fixed in `e8fa7e4284`),
///    and the file is gone once the child has closed it;
///  * moves a handle within the process: the moved handle keeps the owner's
///    identity;
///  * copies a handle within the process and closes the first handle: the
///    copy keeps the owner's identity and final path;
///  * duplicates a workspace handle within the process and closes the first
///    handle, then opens another workspace file at the freed value: that
///    handle reports the other file's identity, and a rename through it
///    moves the other file (the new name holds its content), as on the host.
///
/// The rename results, which names exist and what they hold are compared
/// with a host run of the probe on identical files. Until this test's commit the moved handle's entry in
/// the shim's handle map outlived it, and the object opened at the value
/// reported the workspace file's identity and final path and a rename
/// through it renamed the workspace file, and a file opened at the value of
/// a closed duplicate's first handle was registered as the duplicate's file
/// (issue `2026-10-06-a-handle-moved-away-with-duplicate-close-source-stays-in-the-shims-handle-map`, fixed in `2873ec5119`,
/// closed by that commit). Until the `NtDuplicateObject` cases' commit the
/// same moves through `NtDuplicateObject` did all of that, its child read the
/// backstore copy's identity, and a copy made with it within the process read
/// the backstore copy's identity: 24 violations on 9d939c3f7
/// (issue `2026-10-06-a-handle-moved-away-with-ntduplicateobject-stays-in-the-shims-handle-map`, fixed in `a755c24c41`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_handle_given_up_leaves_nothing_at_its_value() {
    const TEST: &str = "a_handle_given_up_leaves_nothing_at_its_value";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let other = PathBuf::from(system_root).join("win.ini");
    if !other.exists() {
        skip(TEST, &format!("{} does not exist", other.display()));
        return;
    }
    let seed = |dir: &std::path::Path| {
        for name in HANDOFF_MOVE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).expect("seed file");
        }
    };
    // The host's answers, on identical files.
    let host_dir = fresh_git_workspace();
    seed(host_dir.path());
    let host = host_probe_report(&[
        "handoff-move".as_ref(),
        "MOVE".as_ref(),
        host_dir.path().as_os_str(),
        other.as_os_str(),
    ]);
    let host_get = |key: &str| host.get(key).map(String::as_str).unwrap_or("<missing>");
    // The results that must match the host's. `MOVE_MD_HELD` / `MOVE_NTMD_HELD`
    // — the name while the child holds the moved handle with its delete
    // pending — read as delete-pending (`ERROR_ACCESS_DENIED`) since the
    // commit that closed
    // issue `2026-10-07-a-delete-pending-workspace-object-reads-as-present`, fixed in `e8fa7e4284`
    // (present before).
    const AS_ON_THE_HOST: [&str; 13] = [
        "MOVE_MV_RENAME",
        "MOVE_MV_AFTER",
        "MOVE_NT_RENAME",
        "MOVE_NT_AFTER",
        "MOVE_MD_SET",
        "MOVE_MD_HELD",
        "MOVE_MD_AFTER",
        "MOVE_NTMD_SET",
        "MOVE_NTMD_HELD",
        "MOVE_NTMD_AFTER",
        "MOVE_RU_RENAME",
        "MOVE_RU_RENAMED",
        "MOVE_RU_ONE",
    ];
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    let mut lines = vec![format!("[host] {}", host_dir.path().display())];
    for key in AS_ON_THE_HOST {
        lines.push(format!("  {key}={}", host_get(key)));
    }
    contexts.push(lines.join("\n"));
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        seed(workspace.path());
        let script = format!(
            "P={probe}; \"$P\" handoff-move MOVE {dir} {other}; echo HANDOFF_MOVE_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            dir = bash_single_quote(&workspace.path().to_string_lossy()),
            other = bash_single_quote(&other.to_string_lossy()),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider, "--"])
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        let get = |key: &str| sandboxed.get(key).map(String::as_str).unwrap_or("<missing>");
        if !output.stdout.contains("HANDOFF_MOVE_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        let mut expect = |key: &str, want: &str, why: &str| {
            if get(key) != want {
                violations.push(format!("({label}) {key}={}: {why} {want}", get(key)));
            }
        };
        for key in [
            "MOVE_MV_CHILD_DUP",
            "MOVE_NT_CHILD_DUP",
            "MOVE_MD_CHILD_DUP",
            "MOVE_NTMD_CHILD_DUP",
            "MOVE_SM_DUP",
            "MOVE_NTSM_DUP",
            "MOVE_CP_DUP",
            "MOVE_NTCP_DUP",
            "MOVE_RU_DUP",
            "MOVE_MV_CHILD",
            "MOVE_NT_CHILD",
            "MOVE_MD_CHILD",
            "MOVE_NTMD_CHILD",
        ] {
            let want = if key.ends_with("_CHILD") {
                "OK:exit=0"
            } else {
                "OK"
            };
            expect(key, want, "expected");
        }
        // The value must have been reused, or the case proves nothing.
        for case in ["MV", "NT", "RU"] {
            expect(
                &format!("MOVE_{case}_REUSED"),
                "yes",
                "an open must land on the freed value:",
            );
        }
        for class in HANDOFF_CLASSES {
            let own = get(&format!("MOVE_OTHER_{class}")).to_string();
            // Moved into a child, by kernel32 and by ntdll.
            for case in ["MV", "NT"] {
                let owner = get(&format!("MOVE_{case}_OWNER_{class}")).to_string();
                expect(
                    &format!("MOVE_{case}_CHILD_{class}"),
                    &owner,
                    "the moved handle's owner reads",
                );
                expect(
                    &format!("MOVE_{case}_REUSED_{class}"),
                    &own,
                    "win.ini reads, at any other value,",
                );
            }
            // Copied within the process, by kernel32 and by ntdll: the copy
            // outlives the first handle and still names the owner's object.
            for case in ["CP", "NTCP"] {
                let owner = get(&format!("MOVE_{case}_OWNER_{class}")).to_string();
                expect(
                    &format!("MOVE_{case}_COPY_{class}"),
                    &owner,
                    "the copied handle's owner reads",
                );
            }
            // Moved within the process, by kernel32 and by ntdll.
            for case in ["SM", "NTSM"] {
                let owner = get(&format!("MOVE_{case}_OWNER_{class}")).to_string();
                expect(
                    &format!("MOVE_{case}_MOVED_{class}"),
                    &owner,
                    "the moved handle's owner reads",
                );
                if get(&format!("MOVE_{case}_REUSED")) == "yes" {
                    expect(
                        &format!("MOVE_{case}_REUSED_{class}"),
                        &own,
                        "win.ini reads, at any other value,",
                    );
                }
            }
            let own = get(&format!("MOVE_RU_TWO_{class}")).to_string();
            expect(
                &format!("MOVE_RU_REUSED_{class}"),
                &own,
                "reuse2.txt reads, at any other value,",
            );
        }
        let own_path = get("MOVE_OTHER_PATH").to_string();
        expect("MOVE_MV_REUSED_PATH", &own_path, "win.ini's final path is");
        expect("MOVE_NT_REUSED_PATH", &own_path, "win.ini's final path is");
        for case in ["CP", "NTCP"] {
            let owner_path = get(&format!("MOVE_{case}_OWNER_PATH")).to_string();
            expect(
                &format!("MOVE_{case}_COPY_PATH"),
                &owner_path,
                "the copied handle's owner's final path is",
            );
        }
        for key in AS_ON_THE_HOST {
            expect(key, host_get(key), "the host says");
        }
        let mut lines = Vec::new();
        for (key, value) in sandboxed.iter().filter(|(k, _)| k.starts_with("MOVE_")) {
            lines.push(format!("  {key}={value}"));
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// How `drive_alias_probe handoff-delete` passes a handle marked for
/// deletion to a child (its `DELETE_HANDOFFS`).
const HANDOFF_DELETE_WAYS: [&str; 9] = [
    "INHERIT",
    "INHERIT_EXIT",
    "DUP",
    "DUP_MOVE",
    "DUP_MOVE_EXIT",
    "NT_DUP",
    "NT_MOVE",
    "OWNER_LAST",
    "CANCEL",
];

/// Every `(object, mark, way)` case `drive_alias_probe handoff-delete` runs,
/// with the name it works on in its `<dir>` (its `handoff_delete_name`):
/// `F` a file, `D` an empty directory; `DISP` a delete disposition, `DOC` a
/// `FILE_FLAG_DELETE_ON_CLOSE` open (which `CANCEL` does not apply to).
fn handoff_delete_cases() -> Vec<(String, String, bool)> {
    let mut cases = Vec::new();
    for object in ["F", "D"] {
        for mark in ["DISP", "DOC"] {
            for way in HANDOFF_DELETE_WAYS {
                if mark == "DOC" && way == "CANCEL" {
                    continue;
                }
                let stem = format!("hd-{object}-{mark}-{way}").to_ascii_lowercase();
                let name = if object == "F" {
                    format!("{stem}.txt")
                } else {
                    stem
                };
                cases.push((format!("HD_{object}_{mark}_{way}"), name, object == "D"));
            }
        }
    }
    cases
}

/// **A delete pending on a workspace handle travels with the handle into
/// another process, and the object goes when the last handle anywhere is
/// closed** (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8
/// passed handles).
///
/// NTFS keeps a delete per file, not per process: a file or directory marked
/// for deletion — with a delete disposition
/// (<https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_disposition_info>)
/// or opened `FILE_FLAG_DELETE_ON_CLOSE`
/// (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew>)
/// — is deleted when the last handle to it is closed, in whichever process
/// holds it then. On the interpose transport (§ 5.8 map on) and the WinFsp
/// transport a sandboxed process (`drive_alias_probe handoff-delete`) marks a
/// workspace file and an empty workspace directory for deletion both ways and
/// passes the handle to a child created suspended: inherited (the child
/// closing it, or exiting without closing it), duplicated with
/// `DuplicateHandle` and `NtDuplicateObject` (the owner then closing its own
/// handle), moved with `DUPLICATE_CLOSE_SOURCE` through each (the child
/// closing it, or exiting), duplicated with the owner's handle closed last,
/// and duplicated with the delete cancelled in the child
/// (`DeleteFile = FALSE`). Which names exist while a handle is held and once
/// every handle is closed, and what every call answered, are compared with a
/// host run of the probe on identical objects — a name the host reports
/// delete-pending while it is held (`ERROR_ACCESS_DENIED`, a disposition set
/// and not yet complete) included since the commit that closed
/// issue `2026-10-07-a-delete-pending-workspace-object-reads-as-present`, fixed in `e8fa7e4284`
/// (16 such reads per transport reported the object present before it).
///
/// Until this test's commit the delete was state of the owner's shim alone:
/// the receiver adopted the handle with none, so the object survived when
/// the child held the last handle, a `FILE_FLAG_DELETE_ON_CLOSE` object went
/// at the owner's close while the child still held it, and a cancel in the
/// child did not reach the owner, whose close deleted the object — 46
/// violations on each transport at a755c24c4, 16 of them the delete-pending
/// reads excluded above
/// (issue `2026-10-06-a-delete-on-close-set-before-a-handle-is-passed-to-another-process-is-lost`, fixed in `918608689a`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_delete_pending_on_a_passed_handle_completes_at_its_last_close() {
    const TEST: &str = "a_delete_pending_on_a_passed_handle_completes_at_its_last_close";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let cases = handoff_delete_cases();
    let seed = |dir: &std::path::Path| {
        for (_, name, is_dir) in &cases {
            if *is_dir {
                std::fs::create_dir(dir.join(name)).expect("seed directory");
            } else {
                std::fs::write(dir.join(name), name.as_bytes()).expect("seed file");
            }
        }
    };
    // The host's answers, on identical objects.
    let host_dir = fresh_git_workspace();
    seed(host_dir.path());
    let host = host_probe_report(&[
        "handoff-delete".as_ref(),
        "HD".as_ref(),
        host_dir.path().as_os_str(),
    ]);
    let host_get = |key: &str| host.get(key).map(String::as_str).unwrap_or("<missing>");
    // Every result the probe reports for a case.
    const RESULTS: [&str; 6] = ["SET", "PASS", "CHILD", "CHILD_CANCEL", "HELD", "AFTER"];
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    let mut lines = vec![format!("[host] {}", host_dir.path().display())];
    for (case, _, _) in &cases {
        for result in RESULTS {
            let key = format!("{case}_{result}");
            if host.contains_key(&key) {
                lines.push(format!("  {key}={}", host_get(&key)));
            }
        }
        // The host run itself must have done what the case says, or the
        // comparison proves nothing.
        if !host_get(&format!("{case}_AFTER")).contains(":ERR:2") && !case.ends_with("_CANCEL") {
            violations.push(format!(
                "(host) {case}_AFTER={}: the host did not delete it",
                host_get(&format!("{case}_AFTER"))
            ));
        }
    }
    contexts.push(lines.join("\n"));
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        seed(workspace.path());
        let script = format!(
            "P={probe}; \"$P\" handoff-delete HD {dir}; echo HANDOFF_DELETE_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            dir = bash_single_quote(&workspace.path().to_string_lossy()),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider, "--"])
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        let get = |key: &str| sandboxed.get(key).map(String::as_str).unwrap_or("<missing>");
        if !output.stdout.contains("HANDOFF_DELETE_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        for (case, _, _) in &cases {
            for result in RESULTS {
                let key = format!("{case}_{result}");
                let want = host_get(&key);
                if get(&key) != want {
                    violations.push(format!(
                        "({label}) {key}={}: the host says {want}",
                        get(&key)
                    ));
                }
            }
        }
        // Nothing the session did reached the host workspace.
        for (_, name, _) in &cases {
            if !workspace.path().join(name).exists() {
                violations.push(format!(
                    "({label}) {name} is gone from the host workspace: the session's delete leaked"
                ));
            }
        }
        let mut lines = Vec::new();
        for (key, value) in sandboxed.iter().filter(|(k, _)| k.starts_with("HD_")) {
            lines.push(format!("  {key}={value}"));
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// What NTFS leaves at a `drive_alias_probe delete-pending` case's name while
/// the probe reads it (its `PendingState`), as `GetFileAttributesW` reports it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PendingAtRead {
    /// An ordinary object (`OK`).
    Present,
    /// A delete-pending object (`ERROR_ACCESS_DENIED`, from
    /// `STATUS_DELETE_PENDING`).
    Pending,
    /// No name (`ERROR_FILE_NOT_FOUND`): a POSIX-semantics delete whose
    /// marking open is closed.
    Gone,
}

impl PendingAtRead {
    /// What `GetFileAttributesW` of the name reports in that state.
    fn attrs(self) -> &'static str {
        match self {
            PendingAtRead::Present => "OK",
            PendingAtRead::Pending => "ERR:5",
            PendingAtRead::Gone => "ERR:2",
        }
    }
}

/// How `drive_alias_probe delete-pending` puts a delete on an object and who
/// reads it (its `PENDING_CASES`), and what is at the name on the host while
/// the object is read.
const DELETE_PENDING_CASES: [(&str, PendingAtRead); 18] = [
    ("SELF", PendingAtRead::Pending),
    ("OTHER", PendingAtRead::Pending),
    ("PASSED", PendingAtRead::Pending),
    ("PASSED_OTHER", PendingAtRead::Pending),
    ("CANCELLED", PendingAtRead::Present),
    ("ON_CLOSE", PendingAtRead::Present),
    ("ON_CLOSE_OTHER_OPEN", PendingAtRead::Pending),
    ("DISP_OTHER_OPEN", PendingAtRead::Pending),
    ("DISP_POSIX_OTHER_OPEN", PendingAtRead::Gone),
    ("ON_CLOSE_KEPT_BY_CHILD", PendingAtRead::Pending),
    ("DISP_KEPT_BY_CHILD", PendingAtRead::Pending),
    ("ON_CLOSE_SET_BY_CHILD", PendingAtRead::Pending),
    ("DISP_SET_BY_CHILD", PendingAtRead::Pending),
    ("ON_CLOSE_PASSED_OTHER_OPEN", PendingAtRead::Pending),
    ("DISP_PASSED_OTHER_OPEN", PendingAtRead::Pending),
    ("ON_CLOSE_KEEPER_PASSED", PendingAtRead::Pending),
    ("DISP_KEEPER_PASSED", PendingAtRead::Pending),
    ("DISP_KEEPER_CANCELLED", PendingAtRead::Present),
];

/// Every `(case key, name, is a directory, state at the read)`
/// `drive_alias_probe delete-pending` runs, with the name it works on in its
/// `<dir>` (its `delete_pending_name`).
fn delete_pending_cases() -> Vec<(String, String, bool, PendingAtRead)> {
    let mut cases = Vec::new();
    for object in ["F", "D"] {
        for (how, state) in DELETE_PENDING_CASES {
            let stem = format!("dp-{object}-{how}").to_ascii_lowercase().replace('_', "-");
            let name = if object == "F" {
                format!("{stem}.txt")
            } else {
                stem
            };
            cases.push((format!("DP_{object}_{how}"), name, object == "D", state));
        }
    }
    cases
}

/// **A workspace object with a delete pending reads as delete-pending, by
/// name, to every process, as on the host** (`Local-Sandboxing-on-Windows.md`
/// § 1.2 transparency, § 5.8 "A delete pending").
///
/// On NTFS a file or directory whose delete disposition is set stays in its
/// directory until its last handle is closed, and every open of it fails
/// `STATUS_DELETE_PENDING` — `ERROR_ACCESS_DENIED` from Win32
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>).
/// On the interpose transport (§ 5.8 map on) and the WinFsp transport a
/// sandboxed process (`drive_alias_probe delete-pending`) puts a delete on a
/// workspace file and an empty workspace directory and reads them by name
/// with every path-based call — `GetFileAttributes{,Ex}W`,
/// `NtQueryAttributesFile`, `CreateFileW` (`OPEN_EXISTING`, `OPEN_ALWAYS`,
/// `CREATE_NEW`), `NtOpenFile`, `FindFirstFileW` of the name, both listings
/// of its directory, `CreateDirectoryW`, `MoveFileExW` onto and from it, with
/// and without replacing, `DeleteFileW` / `RemoveDirectoryW`, and for a
/// directory a listing of it and a lookup and a create inside it: while the
/// process that set a disposition holds it, from a process given nothing,
/// while only a child the handle was passed to holds it (read from the owner
/// and from a third process), after the disposition is cancelled, through a
/// `FILE_FLAG_DELETE_ON_CLOSE` open (pending only once that open is closed
/// while another holds the object), and through a disposition set on one
/// open while another holds the object. The delete belongs to the object,
/// not to the open that asked for it: marked through one open — by
/// `FILE_FLAG_DELETE_ON_CLOSE` or a disposition — and that open closed while
/// another open holds the object, it is pending until the other open is
/// closed too, whether the other open is in this process, in a child, or
/// passed to a child that alone holds it, and whether the marking open is
/// this process's, a child's, or passed to a child that closes it; a
/// disposition with POSIX semantics takes the name at the marking open's
/// close, and one cancelled through the other open leaves an ordinary
/// object. Every answer, and which names are left once every handle is
/// closed, are compared with a host run of the probe on identical objects;
/// the host workspace is unchanged.
///
/// `MOVE_TO`, a `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`, which the
/// host refuses `ERROR_ALREADY_EXISTS` for any existing name, is compared
/// since the session renames replacing only as asked (2026-10-08,
/// [`e2e_windows_sandbox_a_rename_replaces_only_as_on_the_host`]). A
/// directory renamed through the handle that holds its delete is refused
/// `ERROR_ACCESS_DENIED` in the session, as ReFS refuses it, where NTFS says
/// `ERROR_FILE_NOT_FOUND`; on an NTFS host that cell is reported in the
/// context (agent-harbor-pm
/// `issues/2026-10-08-a-delete-pending-directory-renamed-through-its-handle-is-refused-where-ntfs-says-not-found.md`).
///
/// Until this test's commit every by-name read reported a delete-pending
/// object present, a create or a replacing rename onto its name took it, a
/// rename through the handle that holds it moved it, and an open of a
/// delete-pending directory failed `ERROR_IO_DEVICE` — 82 of the 290 results
/// compared differed on each transport at 918608689
/// (issue `2026-10-07-a-delete-pending-workspace-object-reads-as-present`, fixed in `e8fa7e4284`,
/// closed by that commit). Until 2026-10-08 a delete marked through one open
/// completed at that open's last close (`FILE_FLAG_DELETE_ON_CLOSE`: the name
/// went while another open held the object) or was lost (a disposition: the
/// name read as present, and stayed once every handle was closed) — 235 of
/// the 651 results compared differed on each transport at 0429f1e5b, all in
/// the 20 cases another open holds
/// (issue `2026-10-07-a-delete-marked-through-one-open-completes-while-another-open-holds-the-object`, fixed in `fd8c6ddce3`,
/// closed by that change).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_delete_pending_workspace_object_reads_as_on_the_host() {
    delete_pending_reads_as_on_the_host(
        "a_delete_pending_workspace_object_reads_as_on_the_host",
        DeletePendingPlace::Workspace,
    );
}

/// **A writable carve-out object with a delete pending reads as on the host,
/// to every process, and goes when the host would** (`Local-Sandboxing-on-Windows.md`
/// § 1.2, § 5.2 row 4: a `--mount-rw` carve-out is direct host read/write, so
/// a delete there is the host's).
///
/// The cases, calls and comparison of
/// [`e2e_windows_sandbox_a_delete_pending_workspace_object_reads_as_on_the_host`],
/// in a carve-out instead of the workspace, on both transports — on each, a
/// carve-out object is reached through the AgentHarborFS WinFsp volume, which
/// passes it through to the host. Every answer is compared with a host run of
/// the probe on identical objects, and which names are left in the carve-out
/// once every handle is closed with which the host run left.
///
/// Until 2026-10-08 the WinFsp adapter made a carve-out delete at the close of
/// the open that set it, with `std::fs::remove_file` / `remove_dir` on the
/// host path, and so 198 of the 651 results differed on each transport at
/// fd8c6ddce (agent-harbor-pm
/// `issues/2026-10-08-a-delete-in-a-carve-out-is-made-at-the-marking-opens-close.md`):
/// with another open holding the object the name read as gone, a create took
/// it, a cancel through the other open was lost, a directory stayed once
/// every handle was closed, and a rename through the handle that held the
/// delete succeeded.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_delete_pending_carveout_object_reads_as_on_the_host() {
    delete_pending_reads_as_on_the_host(
        "a_delete_pending_carveout_object_reads_as_on_the_host",
        DeletePendingPlace::Carveout,
    );
}

/// Where [`delete_pending_reads_as_on_the_host`] puts its objects.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeletePendingPlace {
    /// The workspace: a delete is the session's, and the host workspace is
    /// unchanged.
    Workspace,
    /// A `--mount-rw` carve-out: a delete is the host's.
    Carveout,
}

/// The pm issue a `drive_alias_probe delete-pending` result that does not
/// yet read as on the host is recorded in, for objects in `place` and the
/// result `key` the host answers `want`; `None` for every result that must.
fn delete_pending_known_gap(
    place: DeletePendingPlace,
    key: &str,
    want: &str,
) -> Option<&'static str> {
    const DELETE_PENDING_RENAME: &str = "agent-harbor-pm issues/2026-10-08-a-delete-pending-directory-renamed-through-its-handle-is-refused-where-ntfs-says-not-found.md";
    match place {
        // The session refuses a delete-pending directory's rename through
        // its handle `ERROR_ACCESS_DENIED`, as ReFS does, where NTFS says
        // `ERROR_FILE_NOT_FOUND`.
        DeletePendingPlace::Workspace if key == "DP_D_SELF_RENAME_HELD" && want == "ERR:2" => {
            Some(DELETE_PENDING_RENAME)
        }
        DeletePendingPlace::Workspace => None,
        DeletePendingPlace::Carveout => carveout_delete_pending_known_gap(key),
    }
}

/// [`delete_pending_known_gap`] in a carve-out.
fn carveout_delete_pending_known_gap(key: &str) -> Option<&'static str> {
    const CARVE_OUT_RENAME: &str = "agent-harbor-pm issues/2026-10-08-a-rename-in-a-carve-out-is-judged-by-the-winfsp-volume-not-by-the-host.md";
    // A `MoveFileExW` without replace onto an existing name: the WinFsp
    // volume refuses it `ERROR_ACCESS_DENIED` before the host is asked.
    if key.ends_with("_MOVE_TO") {
        return Some(CARVE_OUT_RENAME);
    }
    None
}

/// The body of the delete-pending e2e tests: `drive_alias_probe
/// delete-pending` on objects in `place`, on the host and in a session on
/// each transport, every result compared.
fn delete_pending_reads_as_on_the_host(test: &str, place: DeletePendingPlace) {
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(test, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let cases = delete_pending_cases();
    const SPARE: &str = "dp-spare.txt";
    let seed = |dir: &std::path::Path| {
        for (_, name, is_dir, _) in &cases {
            if *is_dir {
                std::fs::create_dir(dir.join(name)).expect("seed directory");
            } else {
                std::fs::write(dir.join(name), name.as_bytes()).expect("seed file");
            }
        }
        std::fs::write(dir.join(SPARE), b"spare").expect("seed spare");
    };
    // Which of the seeded names are in `dir`.
    let names_in = |dir: &std::path::Path| -> Vec<(String, bool)> {
        cases
            .iter()
            .map(|(_, name, _, _)| name.as_str())
            .chain([SPARE])
            .map(|name| (name.to_string(), dir.join(name).symlink_metadata().is_ok()))
            .collect()
    };
    // The host's answers, on identical objects.
    let host_dir = fresh_git_workspace();
    seed(host_dir.path());
    let host = host_probe_report(&[
        "delete-pending".as_ref(),
        "DP".as_ref(),
        host_dir.path().as_os_str(),
    ]);
    let host_left = names_in(host_dir.path());
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    let host_keys: Vec<(&String, &String)> =
        host.iter().filter(|(k, _)| k.starts_with("DP_")).collect();
    contexts.push(format!(
        "[host] {}\n{}",
        host_dir.path().display(),
        host_keys
            .iter()
            .map(|(k, v)| format!("  {k}={v}"))
            .collect::<Vec<_>>()
            .join("\n")
    ));
    // The host run itself must have done what each case says, or the
    // comparison proves nothing: a pending object reads as delete-pending,
    // a name a POSIX-semantics delete took as not found, any other as
    // present, and every handle closed leaves a deleted one gone.
    for (case, _, _, state) in &cases {
        let attrs = host.get(&format!("{case}_ATTRS")).map(String::as_str);
        let want = Some(state.attrs());
        if attrs != want {
            violations.push(format!(
                "(host) {case}_ATTRS={attrs:?}: the host run should read {want:?}"
            ));
        }
        let after = host.get(&format!("{case}_AFTER")).map(String::as_str);
        let deleted = !case.ends_with("_CANCELLED");
        if after.is_some_and(|a| a.ends_with(":ERR:2")) != deleted {
            violations.push(format!(
                "(host) {case}_AFTER={after:?}: the host run should {}delete it",
                if deleted { "" } else { "not " }
            ));
        }
    }
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let carveout = tempfile::tempdir().expect("carve-out tempdir");
        let objects = match place {
            DeletePendingPlace::Workspace => workspace.path(),
            DeletePendingPlace::Carveout => carveout.path(),
        };
        seed(objects);
        let script = format!(
            "P={probe}; \"$P\" delete-pending DP {dir}; echo DELETE_PENDING_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            dir = bash_single_quote(&objects.to_string_lossy()),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider]);
        if place == DeletePendingPlace::Carveout {
            cmd.arg("--mount-rw").arg(carveout.path());
        }
        cmd.arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{test}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("DELETE_PENDING_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        for (key, want) in &host_keys {
            let got = sandboxed.get(*key).map(String::as_str).unwrap_or("<missing>");
            if got == want.as_str() {
                continue;
            }
            if let Some(issue) = delete_pending_known_gap(place, key, want) {
                contexts.push(format!(
                    "({label}) {key}={got}: the host says {want}, a known gap: {issue}"
                ));
                continue;
            }
            violations.push(format!("({label}) {key}={got}: the host says {want}"));
        }
        for key in sandboxed.keys().filter(|k| k.starts_with("DP_")) {
            if !host.contains_key(key) {
                violations.push(format!(
                    "({label}) {key}: the host run reports no such result"
                ));
            }
        }
        match place {
            // Nothing the session did reached the host workspace.
            DeletePendingPlace::Workspace => {
                for (name, present) in names_in(workspace.path()) {
                    if !present {
                        violations.push(format!(
                            "({label}) {name} is gone from the host workspace: the session's delete leaked"
                        ));
                    }
                }
            }
            // The carve-out is the host: it is left as the host run left
            // its directory.
            DeletePendingPlace::Carveout => {
                for ((name, present), (_, on_host)) in
                    names_in(carveout.path()).into_iter().zip(&host_left)
                {
                    if present != *on_host {
                        violations.push(format!(
                            "({label}) {name} is {} in the carve-out once every handle is closed; the host run left it {}",
                            if present { "present" } else { "gone" },
                            if *on_host { "present" } else { "gone" },
                        ));
                    }
                }
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            sandboxed
                .iter()
                .filter(|(k, _)| k.starts_with("DP_"))
                .map(|(k, v)| format!("  {k}={v}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    diag(&format!("[{test}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{test}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The names `drive_alias_probe surviving-handle` expects its caller to make
/// in its directory: a file holding its own name for each event (`F`), an
/// empty directory for each event but `REPLACED` (`D`), and
/// `sh-d-moved\inner.txt`. Returned as `(relative path, Some(content))` for a
/// file and `(relative path, None)` for a directory, parents first.
fn surviving_handle_fixture() -> Vec<(String, Option<String>)> {
    let mut items = Vec::new();
    for event in ["posix", "delete", "moved", "replaced"] {
        let file = format!("sh-f-{event}.txt");
        items.push((file.clone(), Some(file)));
        if event != "replaced" {
            items.push((format!("sh-d-{event}"), None));
        }
    }
    items.push((
        r"sh-d-moved\inner.txt".to_string(),
        Some("inner".to_string()),
    ));
    items
}

/// The pm issue a `drive_alias_probe surviving-handle` result on the WinFsp
/// volume that does not yet read as on the host is recorded in, for the
/// result `key` the volume answers `got` and the host `want`; `None` for
/// every result that must match.
///
/// What remains is WinFsp's driver answering, for an object a
/// POSIX-semantics delete or replace took the name of, through the opens
/// that still hold it, without asking the file system:
/// `FileStandardInformation` reports one link where NTFS reports none
/// (WinFsp's `FspFsvolQueryStandardInformation` sets `NumberOfLinks = 1`) and
/// — for an object another file replaced — no pending delete where NTFS
/// reports one, `FileNameInformation` the name the object had where NTFS
/// reports its `\$Extend\$Deleted` name, and a create relative to a removed
/// directory reaches the file system under the directory's old name
/// (`STATUS_OBJECT_PATH_NOT_FOUND`) where NTFS refuses it
/// `STATUS_DELETE_PENDING`
/// (<https://github.com/winfsp/winfsp/blob/master/src/sys/fileinfo.c>).
/// (The adapter's listings held no `.` and `..` until 2026-10-09, so a
/// removed — empty — directory listed as not found.)
fn surviving_handle_known_gap(key: &str, got: &str, want: &str) -> Option<&'static str> {
    const WINFSP_DRIVER: &str = "agent-harbor-pm issues/2026-10-09-winfsps-driver-answers-for-an-object-that-lost-its-name-as-if-it-had-it.md";
    // `SH_<object>_<event>_…`: the object's name, as the probe makes it.
    let mut parts = key.splitn(4, '_');
    let (Some("SH"), Some(object), Some(event)) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let stem = format!("sh-{object}-{event}").to_ascii_lowercase();
    let name = if matches!(object, "F" | "N") {
        format!("{stem}.txt")
    } else {
        stem
    };
    let one_link = want.contains("links=0")
        && (got == want.replace("links=0", "links=1")
            || key.contains("_REPLACED_")
                && got == want.replace("links=0,pending=1", "links=1,pending=0"));
    let old_name = (key.ends_with("_NAME") || key.ends_with("_NAME_RENAMED"))
        && want == "OK:$Deleted"
        && got == format!("OK:{name}");
    let create_in =
        key.ends_with("_CREATE_IN") && want == "ERR:0xc0000056" && got == "ERR:0xc000003a";
    (one_link || old_name || create_in).then_some(WINFSP_DRIVER)
}

/// Make [`surviving_handle_fixture`] in `dir`.
fn seed_surviving_handle_fixture(dir: &std::path::Path) {
    for (rel, content) in surviving_handle_fixture() {
        let path = dir.join(&rel);
        match content {
            Some(content) => std::fs::write(&path, content).expect("seed fixture file"),
            None => std::fs::create_dir(&path).expect("seed fixture directory"),
        }
    }
}

/// **An open keeps working on its object once the object's name is taken
/// from under it, on the WinFsp volume as on the host**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8 "A delete
/// belongs to the object"; `AgentHarborFS-WinFsp-Adapter.md`).
///
/// The volume takes POSIX semantics (`SupportsPosixUnlinkRename`): a delete
/// with POSIX semantics — and `DeleteFileW`, which asks for it first — takes
/// the name at the deleting open's cleanup while other opens hold the object,
/// and NTFS keeps every such open working on its object until it is closed:
/// it reads, writes, is resized, has its times set, is flushed and is queried
/// by handle. So does an open whose object another open renames, or whose
/// name another file is renamed onto with POSIX semantics
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>).
///
/// A process the interpose shim cannot hook reaches a branch object only
/// through the volume (§ 2.1, § 5.8). This test is such a process: it runs
/// `drive_alias_probe surviving-handle` with no shim on a branch of a
/// dedicated WinFsp host — on files and directories of the lower layer (the
/// workspace) and ones the probe makes in the branch — and on identical
/// objects in a host directory on the workspace's volume, and compares every
/// answer; the host workspace is unchanged.
///
/// What WinFsp's driver answers itself for such an object is compared as a
/// known gap naming its pm issue ([`surviving_handle_known_gap`]).
///
/// Until this test's commit the adapter looked a branch object up by the
/// name the open was made by for every query, time change and listing
/// through the open, renamed whatever had the name WinFsp passed, a
/// directory's node was dropped at its removal while opens held it, a
/// removed lower-layer file came back, and a lower-layer directory could not
/// be removed or renamed: on 5ab835fd6 154 of the 242 results differed from
/// the host's — through the surviving open of a removed or renamed object
/// every query, write, resize, time change, flush and listing failed
/// `ERROR_FILE_NOT_FOUND`, an open whose object another file replaced
/// answered for the replacement, and a rename through it renamed the
/// replacement (agent-harbor-pm
/// `issues/2026-10-09-an-open-of-a-branch-object-on-the-winfsp-volume-fails-once-its-name-is-taken.md`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_winfsp_an_open_keeps_its_object_once_its_name_is_taken_as_on_the_host() {
    use ah_fs_snapshots::{AgentHarborFsProvider, FsSnapshotProvider as _, WorkingCopyMode};
    const TEST: &str = "an_open_keeps_its_object_once_its_name_is_taken_as_on_the_host";
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let workspace = fresh_git_workspace();
    seed_surviving_handle_fixture(workspace.path());
    // The host's answers, on identical objects on the workspace's volume.
    let host_dir = fresh_git_workspace();
    seed_surviving_handle_fixture(host_dir.path());
    let host = host_probe_report(&[
        "surviving-handle".as_ref(),
        "SH".as_ref(),
        host_dir.path().as_os_str(),
    ]);
    let extra_args = vec![
        std::ffi::OsString::from("--workspace-root"),
        workspace.path().as_os_str().to_os_string(),
    ];
    let Some(winfsp) = start_dedicated_winfsp_host(TEST, &extra_args) else {
        return;
    };
    let provider = AgentHarborFsProvider::new();
    let prepared = provider
        .prepare_writable_workspace_with_socket(
            workspace.path(),
            WorkingCopyMode::CowOverlay,
            &winfsp.control_path(),
        )
        .unwrap_or_else(|e| panic!("{TEST}: preparing a branch on the dedicated host: {e:#}"));
    let mounted = host_probe_report(&[
        "surviving-handle".as_ref(),
        "SH".as_ref(),
        prepared.exec_path.as_os_str(),
    ]);
    let mut violations: Vec<String> = Vec::new();
    let host_keys: Vec<(&String, &String)> =
        host.iter().filter(|(k, _)| k.starts_with("SH_")).collect();
    // The host run must itself have taken every name and kept every open
    // working, or the comparison proves nothing.
    for (key, value) in &host_keys {
        let event_ok = key.ends_with("_EVENT") && value.starts_with("OK");
        let read_ok = key.ends_with("_READ") && value.starts_with("OK");
        if (key.ends_with("_EVENT") || key.ends_with("_READ")) && !(event_ok || read_ok) {
            violations.push(format!("(host) {key}={value}: the host run should succeed"));
        }
    }
    if host_keys.is_empty() {
        violations.push("(host) the probe reported nothing".to_string());
    }
    let mut known: Vec<String> = Vec::new();
    for (key, want) in &host_keys {
        let got = mounted.get(*key).map(String::as_str).unwrap_or("<missing>");
        if got == want.as_str() {
            continue;
        }
        if let Some(issue) = surviving_handle_known_gap(key, got, want) {
            known.push(format!(
                "(winfsp) {key}={got}: the host says {want}, a known gap: {issue}"
            ));
            continue;
        }
        violations.push(format!("(winfsp) {key}={got}: the host says {want}"));
    }
    for key in mounted.keys().filter(|k| k.starts_with("SH_")) {
        if !host.contains_key(key) {
            violations.push(format!(
                "(winfsp) {key}={}: the host run reports no such result",
                mounted[key]
            ));
        }
    }
    // Nothing the branch did reached the host workspace.
    for (rel, content) in surviving_handle_fixture() {
        let path = workspace.path().join(&rel);
        let intact = match &content {
            Some(content) => std::fs::read_to_string(&path).ok().as_deref() == Some(content),
            None => path.is_dir(),
        };
        if !intact {
            violations.push(format!(
                "(winfsp) {rel} changed in the host workspace: the branch's change leaked"
            ));
        }
    }
    let context = |report: &std::collections::BTreeMap<String, String>| {
        report
            .iter()
            .filter(|(k, _)| k.starts_with("SH_"))
            .map(|(k, v)| format!("  {k}={v}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let contexts = format!(
        "[host] {}\n{}\n[winfsp] {}\n{}\n[known gaps]\n{}",
        host_dir.path().display(),
        context(&host),
        prepared.exec_path.display(),
        context(&mounted),
        known.join("\n")
    );
    let _ = provider.cleanup(&prepared.cleanup_token);
    drop(winfsp);
    diag(&format!("[{TEST}]\n{contexts}"));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{contexts}",
        violations.len(),
        violations.join("\n"),
    );
}

/// **A link that was already in the workspace before the session is followed
/// in the branch: a path through it and the path of its target are one file**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 — within the boundary the software
/// sees an ordinary Windows system; a link in the workspace is "followed
/// through the session's own view, and the resolved target is classified
/// (§ 5.2)").
///
/// The host workspace holds `sub\three.txt` and, made before the session,
/// `linked` (a junction to `sub`, absolute target) and — where the host lets
/// an unprivileged user make symbolic links — `dlinked` (a relative directory
/// symbolic link to `sub`) and `flinked.txt` (a relative file symbolic link to
/// `sub\three.txt`). On the interpose transport (§ 5.8 map on) and the WinFsp
/// transport the session:
///
///  * reports each link as the host does — its `FindFirstFileW` entry, its
///    `FileAttributeTagInfo` and `FSCTL_GET_REPARSE_POINT` on the link itself
///    — and lists the directory a directory link leads to through it;
///  * writes `sub\three.txt` and reads the new content through every link;
///    creates `linked\four.txt` and reads it as `sub\four.txt`; writes through
///    the file link and reads the target;
///  * sees one file identity for the file through every path.
///
/// The host workspace is unchanged afterwards. Until this test's commit the
/// file behind a link was copied up a second time under the link's path and
/// the copies diverged, and the link was not reported as one
/// (issue `2026-10-05-a-link-already-in-the-workspace-is-not-followed-in-the-branch`, fixed in `b079d924c5`,
/// closed by this test's commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_link_already_in_the_workspace_is_followed_in_the_branch() {
    const TEST: &str = "a_link_already_in_the_workspace_is_followed_in_the_branch";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let dir = workspace.path().join("hj");
        std::fs::create_dir_all(dir.join("sub")).expect("sub");
        std::fs::write(dir.join("sub").join("three.txt"), b"THREE").expect("three");
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let cmd_exe = PathBuf::from(system_root).join("System32").join("cmd.exe");
        let mut mklink = Command::new(&cmd_exe);
        mklink.args(["/c", "mklink", "/J"]).arg(dir.join("linked")).arg(dir.join("sub"));
        let made = bounded_command::output_bounded(mklink);
        assert!(
            dir.join("linked").join("three.txt").exists(),
            "mklink /J failed: {} {}",
            made.stdout,
            made.stderr
        );
        // Symbolic links need SeCreateSymbolicLinkPrivilege or developer
        // mode; without either the junction cells still run.
        let symlinks = std::os::windows::fs::symlink_dir("sub", dir.join("dlinked")).is_ok()
            && std::os::windows::fs::symlink_file(r"sub\three.txt", dir.join("flinked.txt"))
                .is_ok();
        let mut links = vec![("J", "linked")];
        if symlinks {
            links.extend([("D", "dlinked"), ("F", "flinked.txt")]);
        }
        let q = |rel: &str| bash_single_quote(&dir.join(rel).to_string_lossy());

        // The host's own answers, before the session.
        let mut host = std::collections::BTreeMap::new();
        for (key, rel) in &links {
            let path = dir.join(rel);
            host.extend(host_probe_report(&[
                std::ffi::OsStr::new("link"),
                std::ffi::OsStr::new(&format!("L_{key}")),
                path.as_os_str(),
            ]));
        }

        let link_calls: String = links
            .iter()
            .map(|(key, rel)| format!("\"$P\" link L_{key} {}; ", q(rel)))
            .collect();
        let mut identity_items = vec![
            format!("SUB3={}", dir.join(r"sub\three.txt").display()),
            format!("J3={}", dir.join(r"linked\three.txt").display()),
        ];
        let mut symlink_calls = String::new();
        if symlinks {
            identity_items.push(format!("D3={}", dir.join(r"dlinked\three.txt").display()));
            identity_items.push(format!("F={}", dir.join("flinked.txt").display()));
            symlink_calls = format!(
                "\"$P\" read R_D {d3}; \"$P\" read R_F {f}; \
                 \"$P\" write W_F {f} VIAFILE; \"$P\" read R_SUB3_F {sub3}; ",
                d3 = q(r"dlinked\three.txt"),
                f = q("flinked.txt"),
                sub3 = q(r"sub\three.txt"),
            );
        }
        let identity_args: Vec<String> =
            identity_items.iter().map(|i| bash_single_quote(i)).collect();
        // Links are inspected before any write, so the listing through a
        // directory link is the host's; then a write through each path is
        // read back through the other.
        let script = format!(
            "P={probe}; {link_calls}\
             \"$P\" read R0_J {j3}; \
             \"$P\" write W_SUB {sub3} CHANGED; \"$P\" read R_J {j3}; \
             \"$P\" write W_J {j4} FOUR; \"$P\" read R_SUB4 {sub4}; \
             {symlink_calls}\
             \"$P\" identity ID {ids}; echo LINK_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            j3 = q(r"linked\three.txt"),
            j4 = q(r"linked\four.txt"),
            sub3 = q(r"sub\three.txt"),
            sub4 = q(r"sub\four.txt"),
            ids = identity_args.join(" "),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let got = drive_alias_results(&output.stdout);
        let cell = |key: &str| got.get(key).map(String::as_str).unwrap_or("<missing>");
        let mut lines = Vec::new();
        if !output.stdout.contains("LINK_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }

        // Reported as the host reports it.
        for (key, _) in &links {
            for class in ["FIND", "TAG", "REPARSE", "THROUGH"] {
                let name = format!("L_{key}_{class}");
                let want = host.get(&name).map(String::as_str).unwrap_or("<missing>");
                lines.push(format!("  {name}: host={want} sandbox={}", cell(&name)));
                if cell(&name) != want {
                    violations.push(format!(
                        "({label}) {name}: the sandbox reports `{}`, the host `{want}`",
                        cell(&name)
                    ));
                }
            }
        }

        // One file through every path.
        let mut expected = vec![
            ("R0_J", "OK:THREE"),
            ("W_SUB", "OK"),
            ("R_J", "OK:CHANGED"),
            ("W_J", "OK"),
            ("R_SUB4", "OK:FOUR"),
        ];
        if symlinks {
            expected.extend([
                ("R_D", "OK:CHANGED"),
                ("R_F", "OK:CHANGED"),
                ("W_F", "OK"),
                ("R_SUB3_F", "OK:VIAFILE"),
            ]);
        }
        for (key, want) in expected {
            lines.push(format!("  {key}={}", cell(key)));
            if cell(key) != want {
                violations.push(format!("({label}) {key}={}, expected {want}", cell(key)));
            }
        }
        let sub3 = got.get("ID_SUB3_INFO").filter(|v| v.starts_with("OK:"));
        lines.push(format!("  ID_SUB3_INFO={}", cell("ID_SUB3_INFO")));
        if sub3.is_none() {
            violations.push(format!(
                "({label}) sub\\three.txt reports no identity: {}",
                cell("ID_SUB3_INFO")
            ));
        }
        let through: &[&str] = if symlinks {
            &["J3", "D3", "F"]
        } else {
            &["J3"]
        };
        for item in through {
            let name = format!("ID_{item}_INFO");
            lines.push(format!("  {name}={}", cell(&name)));
            if got.get(&name) != sub3 {
                violations.push(format!(
                    "({label}) {name}={}: the file through a link is not sub\\three.txt ({})",
                    cell(&name),
                    cell("ID_SUB3_INFO")
                ));
            }
        }

        // Nothing reached the host workspace.
        let host_three = std::fs::read_to_string(dir.join("sub").join("three.txt"));
        if host_three.as_deref().ok() != Some("THREE") {
            violations.push(format!(
                "({label}) the host's sub\\three.txt changed: {host_three:?}"
            ));
        }
        if dir.join("sub").join("four.txt").exists() {
            violations.push(format!("({label}) sub\\four.txt reached the host"));
        }
        contexts.push(format!(
            "[{label}] symlinks={symlinks} exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// **A directory of the workspace is removed only when it is empty in the
/// session's own view, and a non-empty one is refused as the host refuses it**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 — within the boundary the software
/// sees an ordinary Windows system; `RemoveDirectoryW` fails
/// `ERROR_DIR_NOT_EMPTY` (145) for a directory that is not empty:
/// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-removedirectoryw>).
///
/// The host workspace holds, before the session, `rd\full` (`a.txt`,
/// `sub\inner.txt`), `rd\two` (`one.txt`, `two.txt`) and `rd\mixed`
/// (`low.txt`): directories only the branch's lower layer has. The same
/// sequence of operations runs on an identical host copy and, in the session,
/// on the interpose transport (§ 5.8 map on) and the WinFsp transport, and
/// every answer must be the host's:
///
///  * `RemoveDirectoryW` of `full` and of `full\sub` (lower-only, not
///    empty) — refused, and both still list their entries afterwards;
///  * removing `full` through its handle, by every API that sets a delete
///    disposition — `SetFileInformationByHandle(FileDispositionInfo)` and
///    `(FileDispositionInfoEx)` (the MSYS2 runtime's `rmdir` sets the
///    latter), `NtSetInformationFile(FileDispositionInformation)` and
///    `(FileDispositionInformationEx)` — refused at that call,
///    `ERROR_DIR_NOT_EMPTY` / `STATUS_DIRECTORY_NOT_EMPTY`, and `full` is
///    still there afterwards; opened `FILE_DELETE_ON_CLOSE`, the open
///    succeeds and `full` survives the close, as on the host
///    (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>);
///  * `hd\<api>` (lower-only, one file each) removed through its handle by
///    each of the same five APIs once its file is deleted — accepted, and
///    gone after the close;
///  * `two` after one of its files is deleted — refused; after both — removed,
///    and it stays gone (the final listing of `rd` holds `full` and `hd`);
///  * `mixed` with a file created in the session beside `low.txt` — refused;
///    with only `low.txt` left — refused; with both deleted — removed.
///
/// The host workspace is unchanged afterwards. Until 0943c0a7d a lower-only
/// directory was removed without looking inside it, so the first
/// `RemoveDirectoryW` succeeded and `full`'s whole tree vanished from the
/// session. Until the commit that added the `hd` and the other disposition
/// rows, setting a delete disposition on `full` succeeded on both transports
/// (the interpose shim, which serves the session's workspace handles on both,
/// passed it to the kernel on the directory's empty backstore object), and a
/// `FILE_DELETE_ON_CLOSE` open removed nothing (the daemon's open of the
/// object does not carry the flag), so `hd\on-close` survived its close
/// (issue `2026-10-06-a-delete-disposition-on-a-non-empty-workspace-directory-is-accepted`, fixed in `63da55ebab`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_workspace_directory_is_removed_only_when_empty() {
    const TEST: &str = "a_workspace_directory_is_removed_only_when_empty";
    /// The probe calls, in order: (subcommand, key, path relative to the
    /// tree, extra argument).
    const STEPS: &[(&str, &str, &str, &str)] = &[
        ("rmdir", "RM_FULL", "full", ""),
        ("rmdir", "RM_SUB", r"full\sub", ""),
        ("rmdir-disposition", "RMD_FULL", "full", "info"),
        ("rmdir-disposition", "RMD_FULL_EX", "full", "info-ex"),
        ("rmdir-disposition", "RMD_FULL_NT", "full", "nt"),
        ("rmdir-disposition", "RMD_FULL_NTEX", "full", "nt-ex"),
        ("rmdir-disposition", "RMD_FULL_DOC", "full", "on-close"),
        ("list", "LS_FULL", "full", ""),
        ("delete", "DEL_HD_INFO", r"hd\info\x.txt", ""),
        ("rmdir-disposition", "RMD_HD_INFO", r"hd\info", "info"),
        ("delete", "DEL_HD_EX", r"hd\info-ex\x.txt", ""),
        ("rmdir-disposition", "RMD_HD_EX", r"hd\info-ex", "info-ex"),
        ("delete", "DEL_HD_NT", r"hd\nt\x.txt", ""),
        ("rmdir-disposition", "RMD_HD_NT", r"hd\nt", "nt"),
        ("delete", "DEL_HD_NTEX", r"hd\nt-ex\x.txt", ""),
        ("rmdir-disposition", "RMD_HD_NTEX", r"hd\nt-ex", "nt-ex"),
        ("delete", "DEL_HD_DOC", r"hd\on-close\x.txt", ""),
        (
            "rmdir-disposition",
            "RMD_HD_DOC",
            r"hd\on-close",
            "on-close",
        ),
        ("list", "LS_HD", "hd", ""),
        ("list", "LS_SUB", r"full\sub", ""),
        ("delete", "DEL_ONE", r"two\one.txt", ""),
        ("rmdir", "RM_TWO_HALF", "two", ""),
        ("delete", "DEL_TWO", r"two\two.txt", ""),
        ("rmdir", "RM_TWO", "two", ""),
        ("write", "W_NEW", r"mixed\new.txt", "NEW"),
        ("list", "LS_MIXED", "mixed", ""),
        ("rmdir", "RM_MIXED_BOTH", "mixed", ""),
        ("delete", "DEL_NEW", r"mixed\new.txt", ""),
        ("rmdir", "RM_MIXED_LOWER", "mixed", ""),
        ("delete", "DEL_LOW", r"mixed\low.txt", ""),
        ("rmdir", "RM_MIXED", "mixed", ""),
        ("list", "LS_RD", "", ""),
    ];

    /// The files of the tree every run starts from.
    const TREE_FILES: &[(&str, &str)] = &[
        (r"full\a.txt", "A"),
        (r"full\sub\inner.txt", "INNER"),
        (r"two\one.txt", "ONE"),
        (r"two\two.txt", "TWO"),
        (r"mixed\low.txt", "LOW"),
        (r"hd\info\x.txt", "X"),
        (r"hd\info-ex\x.txt", "X"),
        (r"hd\nt\x.txt", "X"),
        (r"hd\nt-ex\x.txt", "X"),
        (r"hd\on-close\x.txt", "X"),
    ];

    /// The tree every run starts from, under `dir`.
    fn make_tree(dir: &std::path::Path) {
        for (file, content) in TREE_FILES {
            let file = dir.join(file);
            std::fs::create_dir_all(file.parent().expect("a tree file has a parent"))
                .expect("tree directory");
            std::fs::write(file, content).expect("tree file");
        }
    }

    /// The probe's arguments for one step on the tree at `dir`.
    fn args_for(dir: &std::path::Path, step: (&str, &str, &str, &str)) -> Vec<String> {
        let (sub, key, rel, extra) = step;
        let path = if rel.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(rel)
        };
        let mut args = vec![
            sub.to_string(),
            key.to_string(),
            path.to_string_lossy().into_owned(),
        ];
        if !extra.is_empty() {
            args.push(extra.to_string());
        }
        args
    }

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );

    // The host's answers, on a copy of the tree.
    let host_copy = tempfile::tempdir().expect("host copy");
    let host_dir = host_copy.path().join("rd");
    make_tree(&host_dir);
    let mut host = std::collections::BTreeMap::new();
    for step in STEPS {
        let args = args_for(&host_dir, *step);
        let args: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsStr::new).collect();
        host.extend(host_probe_report(&args));
    }
    // The rule is stated against the host: the sequence must exercise both
    // refusals and removals there.
    for (key, want) in [
        ("RM_FULL", "ERR:145"),
        ("RM_SUB", "ERR:145"),
        ("RMD_FULL_SET", "ERR:145"),
        ("RMD_FULL_EX_SET", "ERR:145"),
        ("RMD_FULL_NT_SET", "ERR:0xc0000101"),
        ("RMD_FULL_NTEX_SET", "ERR:0xc0000101"),
        ("RMD_FULL_DOC_SET", "OK"),
        ("RMD_HD_INFO_SET", "OK"),
        ("RMD_HD_INFO_AFTER", "ERR:2"),
        ("RMD_HD_EX_AFTER", "ERR:2"),
        ("RMD_HD_NT_AFTER", "ERR:2"),
        ("RMD_HD_NTEX_AFTER", "ERR:2"),
        ("RMD_HD_DOC_SET", "OK"),
        ("RMD_HD_DOC_AFTER", "ERR:2"),
        ("RM_TWO_HALF", "ERR:145"),
        ("RM_TWO", "OK"),
        ("RM_MIXED_BOTH", "ERR:145"),
        ("RM_MIXED_LOWER", "ERR:145"),
        ("RM_MIXED", "OK"),
    ] {
        assert_eq!(
            host.get(key).map(String::as_str),
            Some(want),
            "{TEST}: the host answered {key} unexpectedly: {host:?}"
        );
    }

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let dir = workspace.path().join("rd");
        make_tree(&dir);
        let calls: String = STEPS
            .iter()
            .map(|step| {
                let quoted: Vec<String> =
                    args_for(&dir, *step).iter().map(|a| bash_single_quote(a)).collect();
                format!("\"$P\" {}; ", quoted.join(" "))
            })
            .collect();
        let script = format!(
            "P={probe}; {calls}echo RMDIR_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let got = drive_alias_results(&output.stdout);
        let mut lines = Vec::new();
        if !output.stdout.contains("RMDIR_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        for (key, want) in &host {
            let cell = got.get(key).map(String::as_str).unwrap_or("<missing>");
            lines.push(format!("  {key}: host={want} sandbox={cell}"));
            if cell != want {
                violations.push(format!(
                    "({label}) {key}: the sandbox reports `{cell}`, the host `{want}`"
                ));
            }
        }

        // Nothing reached the host workspace.
        for (file, _) in TREE_FILES {
            if !dir.join(file).is_file() {
                violations.push(format!("({label}) the host's {file} is gone"));
            }
        }
        if dir.join(r"mixed\new.txt").exists() {
            violations.push(format!("({label}) mixed\\new.txt reached the host"));
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// **What the session removed from the workspace stays removed on every
/// call, and the name can be made again** (`Local-Sandboxing-on-Windows.md`
/// § 1.2 — a removal in the workspace is a change in the branch, and within
/// the boundary the software sees an ordinary Windows system;
/// `specs/AgentHarborFS/AgentHarborFS.md` § "Copy-up Triggers & Whiteouts").
///
/// The host workspace holds, before the session, directories `rd\ld*` (one
/// file each) and files `rd\lf*.txt` — objects only the branch's lower layer
/// has — and, for the MSYS2 part, `rd\m2\{one,two}.txt`, `rd\mf.txt` and
/// `rd\tree\{x.txt,d\y.txt}`. The same script runs on an identical host copy
/// and, in the session, on the interpose transport (§ 5.8 map on) and the
/// WinFsp transport, and every answer must be the host's. It removes every
/// lower directory (its file, then itself), deletes every lower file, and
/// makes and removes a directory of its own (`sd`); then
///
///  * the first call on a removed name, each on its own name so none sees
///    another's effect: a second `RemoveDirectoryW` / `DeleteFileW`,
///    `CreateDirectoryW` (and a listing of what it made),
///    `CreateFileW(CREATE_NEW)`, `NtCreateFile(FILE_CREATE)`, a create of a
///    child under the removed directory, a listing of the removed directory,
///    a read of the deleted file;
///  * `drive_alias_probe missing` on the removed lower directory, the deleted
///    lower file, the removed session directory and a child under a removed
///    directory: every path-based call in turn (`FindFirstFileW`,
///    `GetFileAttributes{,Ex}W`, `CreateFileW(OPEN_EXISTING)`, `NtOpenFile`,
///    `NtQueryAttributesFile`, `RemoveDirectoryW`, `DeleteFileW`,
///    `MoveFileExW` from and to it, `CreateDirectoryW`,
///    `CreateFileW(CREATE_NEW)`, `NtCreateFile(FILE_CREATE)`);
///  * the listing of `rd`, and the names made again: the directory is new
///    and empty, the file holds what the session wrote;
///  * MSYS2 (`rm`, `rmdir`, `rm -r`, `ls`, `test -d`, `[ -e ]`, `cat`,
///    `mkdir`) on a removed directory, a deleted file and a removed tree.
///
/// The host workspace is unchanged afterwards. Until the commit that added
/// this test the Windows interpose open — which serves the session's
/// workspace opens on both transports — found a removed lower object in the
/// lower layer without looking at the branch's whiteouts and copied it up
/// again: every open of it succeeded, a second removal succeeded, an
/// exclusive create failed `ERROR_FILE_EXISTS` /
/// `STATUS_OBJECT_NAME_COLLISION`, and MSYS2 listed and `test -d`'d a
/// directory it had removed
/// (issue `2026-10-06-opening-a-removed-workspace-directory-brings-it-back`, fixed in `edbb6283a3`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_removed_workspace_object_stays_removed() {
    const TEST: &str = "a_removed_workspace_object_stays_removed";
    /// The lower directories removed in the session, one per first call.
    const LOWER_DIRS: &[&str] = &["ld", "ld_rm", "ld_mk", "ld_cn", "ld_nt", "ld_ch", "ld_ls"];
    /// The lower files deleted in the session.
    const LOWER_FILES: &[&str] = &["lf", "lf_cn", "lf_rd", "lf_del"];
    /// The probe calls after the removals, in order: (subcommand, key, path
    /// relative to `rd`, extra arguments; `@spare` is `rd\spare.txt`).
    const STEPS: &[(&str, &str, &str, &[&str])] = &[
        ("rmdir", "FIRST_LD_RMDIR", "ld_rm", &[]),
        ("mkdir", "FIRST_LD_MKDIR", "ld_mk", &[]),
        ("list", "FIRST_LD_MKDIR_LIST", "ld_mk", &[]),
        ("open", "FIRST_LD_CREATE_NEW", "ld_cn", &["CREATE_NEW"]),
        ("open", "FIRST_LD_FILE_CREATE", "ld_nt", &["FILE_CREATE"]),
        ("write", "FIRST_LD_CHILD", r"ld_ch\new.txt", &["N"]),
        ("list", "FIRST_LD_LIST", "ld_ls", &[]),
        ("open", "FIRST_LF_CREATE_NEW", "lf_cn.txt", &["CREATE_NEW"]),
        ("read", "FIRST_LF_READ_AFTER_CN", "lf_cn.txt", &[]),
        ("read", "FIRST_LF_READ", "lf_rd.txt", &[]),
        ("delete", "FIRST_LF_DELETE", "lf_del.txt", &[]),
        ("missing", "LD", "ld", &["@spare"]),
        ("missing", "LF", "lf.txt", &["@spare"]),
        ("missing", "SD", "sd", &["@spare"]),
        ("missing", "LDCHILD", r"ld_rm\new.txt", &["@spare"]),
        ("list", "LIST_RD", "", &[]),
        ("mkdir", "AGAIN_LD_MKDIR", "ld", &[]),
        ("list", "AGAIN_LD_LIST", "ld", &[]),
        ("write", "AGAIN_LF_WRITE", "lf.txt", &["NEW"]),
        ("read", "AGAIN_LF_READ", "lf.txt", &[]),
        ("list", "AGAIN_LIST_RD", "", &[]),
    ];
    /// The MSYS2 part, run in `rd`.
    /// A listing is `$(ls -A <dir>)` unquoted: the shell joins its lines with
    /// spaces, with no formatting process of its own.
    const MSYS: &str = "rm m2/one.txt m2/two.txt; rmdir m2; echo MSYS_RMDIR=$?; \
        echo MSYS_LS_PARENT=$(ls -A .); \
        ls -a m2 >/dev/null 2>&1; echo MSYS_LS_REMOVED=$?; \
        test -d m2; echo MSYS_TEST_D=$?; \
        [ -e m2 ]; echo MSYS_TEST_E=$?; \
        rmdir m2 2>/dev/null; echo MSYS_RMDIR_AGAIN=$?; \
        mkdir m2; echo MSYS_MKDIR_AGAIN=$?; \
        echo MSYS_LS_AGAIN=$(ls -A m2); \
        rm mf.txt; [ -e mf.txt ]; echo MSYS_FILE_TEST_E=$?; \
        cat mf.txt >/dev/null 2>&1; echo MSYS_FILE_CAT=$?; \
        rm -r tree; echo MSYS_RM_R=$?; \
        [ -e tree ]; echo MSYS_TREE_TEST_E=$?; \
        ls tree >/dev/null 2>&1; echo MSYS_TREE_LS=$?; ";

    /// The files of the tree every run starts from, relative to `rd`.
    fn tree_files() -> Vec<(String, &'static str)> {
        let mut files: Vec<(String, &str)> =
            LOWER_DIRS.iter().map(|d| (format!(r"{d}\x.txt"), "X")).collect();
        files.extend(LOWER_FILES.iter().map(|f| (format!("{f}.txt"), "LOWER")));
        for (file, content) in [
            ("spare.txt", "SPARE"),
            (r"m2\one.txt", "1"),
            (r"m2\two.txt", "2"),
            ("mf.txt", "MF"),
            (r"tree\x.txt", "x"),
            (r"tree\d\y.txt", "y"),
        ] {
            files.push((file.to_string(), content));
        }
        files
    }

    fn make_tree(rd: &std::path::Path) {
        for (file, content) in tree_files() {
            let file = rd.join(file);
            std::fs::create_dir_all(file.parent().expect("a tree file has a parent"))
                .expect("tree directory");
            std::fs::write(file, content).expect("tree file");
        }
    }

    /// The whole script on the tree at `rd`, with the probe at `probe`.
    fn script(probe: &std::path::Path, rd: &std::path::Path) -> String {
        let at = |rel: &str| -> String {
            let path = match rel {
                "" => rd.to_path_buf(),
                "@spare" => rd.join("spare.txt"),
                rel => rd.join(rel),
            };
            bash_single_quote(&path.to_string_lossy())
        };
        let call = |sub: &str, key: &str, rel: &str, extra: &[&str]| -> Vec<String> {
            let mut words = vec![sub.to_string(), key.to_string(), at(rel)];
            words.extend(extra.iter().map(|e| {
                if e.starts_with('@') {
                    at(e)
                } else {
                    bash_single_quote(e)
                }
            }));
            words
        };
        // The removals, in one process.
        let mut removals = Vec::new();
        for dir in LOWER_DIRS {
            let key = dir.to_uppercase();
            removals.push(call(
                "delete",
                &format!("S_DEL_{key}"),
                &format!(r"{dir}\x.txt"),
                &[],
            ));
            removals.push(call("rmdir", &format!("S_RM_{key}"), dir, &[]));
        }
        for file in LOWER_FILES {
            let key = file.to_uppercase();
            removals.push(call(
                "delete",
                &format!("S_DEL_{key}"),
                &format!("{file}.txt"),
                &[],
            ));
        }
        removals.push(call("mkdir", "S_MK_SD", "sd", &[]));
        removals.push(call("write", "S_W_SD", r"sd\y.txt", &["Y"]));
        removals.push(call("delete", "S_DEL_SD", r"sd\y.txt", &[]));
        removals.push(call("rmdir", "S_RM_SD", "sd", &[]));
        // The calls on the removed names, in another: none of them can be
        // answered from anything the removing process holds.
        let after: Vec<Vec<String>> =
            STEPS.iter().map(|(sub, key, rel, extra)| call(sub, key, rel, extra)).collect();
        format!(
            "P={probe}; {removals}{after}cd {rd} && {{ {MSYS}}}; echo REMOVED_PROBE_DONE",
            removals = probe_batch_command(&removals),
            after = probe_batch_command(&after),
            probe = bash_single_quote(&path_for_bash(probe)),
            rd = bash_single_quote(&path_for_bash(rd)),
        )
    }

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );

    // The host's answers, on a copy of the tree.
    let host_copy = tempfile::tempdir().expect("host copy");
    let host_rd = host_copy.path().join("rd");
    make_tree(&host_rd);
    let script_file = BashScript::new(&script(&probe, &host_rd));
    let mut cmd = Command::new(&bash);
    cmd.arg(script_file.file_arg());
    let host_output = bounded_command::output_bounded(cmd);
    assert!(
        host_output.stdout.contains("REMOVED_PROBE_DONE"),
        "{TEST}: the script did not complete on the host:\n{}\n{}",
        host_output.stdout,
        host_output.stderr
    );
    let host = drive_alias_results(&host_output.stdout);
    // The rule is stated against the host: a removed name is gone for every
    // call, and making it again works.
    for (key, want) in [
        ("S_RM_LD", "OK"),
        ("S_DEL_LF", "OK"),
        ("S_RM_SD", "OK"),
        ("FIRST_LD_RMDIR", "ERR:2"),
        ("FIRST_LD_MKDIR", "OK"),
        ("FIRST_LD_MKDIR_LIST", "OK"),
        ("FIRST_LD_CHILD", "ERR:3"),
        ("FIRST_LD_LIST", "ERR:3"),
        ("FIRST_LF_READ", "ERR:2"),
        ("FIRST_LF_DELETE", "ERR:2"),
        ("LD_OPEN", "ERR:2"),
        ("LD_NT_OPEN", "ERR:0xc0000034"),
        ("LD_NT_ATTRS", "ERR:0xc0000034"),
        ("LD_RMDIR", "ERR:2"),
        ("LD_CREATE_NEW", "OK"),
        ("LD_NT_CREATE", "OK"),
        ("LF_OPEN", "ERR:2"),
        ("LF_CREATE_NEW", "OK"),
        ("SD_OPEN", "ERR:2"),
        ("AGAIN_LD_LIST", "OK"),
        ("AGAIN_LF_READ", "OK:NEW"),
        ("MSYS_RMDIR", "0"),
        ("MSYS_LS_REMOVED", "2"),
        ("MSYS_TEST_D", "1"),
        ("MSYS_MKDIR_AGAIN", "0"),
        ("MSYS_TREE_TEST_E", "1"),
    ] {
        assert_eq!(
            host.get(key).map(String::as_str),
            Some(want),
            "{TEST}: the host answered {key} unexpectedly: {host:?}"
        );
    }

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let rd = workspace.path().join("rd");
        make_tree(&rd);
        let script_file = BashScript::new(&script(&probe, &rd));
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let got = drive_alias_results(&output.stdout);
        let mut lines = Vec::new();
        if !output.stdout.contains("REMOVED_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        for (key, want) in &host {
            let cell = got.get(key).map(String::as_str).unwrap_or("<missing>");
            lines.push(format!("  {key}: host={want} sandbox={cell}"));
            if cell != want {
                violations.push(format!(
                    "({label}) {key}: the sandbox reports `{cell}`, the host `{want}`"
                ));
            }
        }

        // Nothing reached the host workspace.
        for (file, content) in tree_files() {
            match std::fs::read_to_string(rd.join(&file)) {
                Ok(text) if text == content => {}
                other => violations.push(format!("({label}) the host's {file} changed: {other:?}")),
            }
        }
        for made in ["sd", r"ld_ch\new.txt"] {
            if rd.join(made).exists() {
                violations.push(format!("({label}) {made} reached the host"));
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// **A name the session took from the workspace — a host link it removed, a
/// directory it renamed away — names a new object when it is made again, and
/// a renamed directory takes its contents with it**
/// (`Local-Sandboxing-on-Windows.md` § 1.2: a change in the workspace is a
/// change in the branch with the semantics it has outside the sandbox;
/// `AgentHarborFS.md` § "Copy-up Triggers & Whiteouts").
///
/// The host workspace holds `rd\tdir\inner.txt` and `rd\lnk`, a junction to
/// `tdir`; the directories `old` (`a.txt`, `sub\b.txt`), `src` (`s.txt`),
/// `dst` (`d.txt`), `twice` (`o.txt`) and `m1` (`x.txt`, `d\y.txt`); and the
/// file `f.txt`. On an identical host copy and, in the session, on the
/// interpose transport (§ 5.8 map on) and the WinFsp transport, the same
/// sequence of `drive_alias_probe` calls:
///
///  * removes the junction (`RemoveDirectoryW`, which removes a link itself),
///    makes a directory at its name and lists it, reads `lnk\inner.txt`
///    through it, writes and deletes a file in it and removes it again;
///  * renames `old` to `moved` (`MoveFileExW`) and lists and reads both
///    names, then makes `old` again and lists and reads below it;
///  * removes `dst` (its file, then itself) and renames `src` onto its name;
///  * renames the file `f.txt` to `g.txt` and reads both names;
///  * renames `twice` away, makes `twice` again with a file in it, renames that
///    away too, and makes `twice` a third time;
///  * and, in MSYS2, `mv m1 m2`, `ls`, `mkdir m1`, `ls`.
///
/// Every answer must be the host's, and the host workspace is unchanged
/// afterwards. A directory the session makes where the workspace had an
/// object must be new and empty, as overlayfs makes one opaque
/// (<https://docs.kernel.org/filesystems/overlayfs.html#whiteouts-and-opaque-directories>);
/// until the commit that added this test it showed the junction target's
/// entries (and could not be removed, `ERROR_DIR_NOT_EMPTY`), a renamed
/// workspace directory stayed under its old name while its new name was
/// empty, and a renamed workspace file stayed readable under its old name
/// only. Measured on `origin/agents` edbb6283a: 33 of the cells differed
/// from the host on each transport, the same 33 on both
/// (issue `2026-10-06-a-directory-made-over-a-removed-host-link-lists-the-links-target`, fixed in `4989e26d95`,
/// issue `2026-10-07-renaming-a-workspace-directory-or-file-leaves-it-at-its-old-name`, fixed in `4989e26d95`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_name_taken_from_the_workspace_is_a_new_object() {
    const TEST: &str = "a_name_taken_from_the_workspace_is_a_new_object";
    /// The probe calls, in order: (subcommand, key, path relative to `rd`,
    /// extra arguments; an extra starting with `@` is a path relative to
    /// `rd` too).
    const STEPS: &[(&str, &str, &str, &[&str])] = &[
        // A removed host junction, and a directory made at its name.
        ("rmdir", "L_RM", "lnk", &[]),
        ("mkdir", "L_MK", "lnk", &[]),
        ("list", "L_LS", "lnk", &[]),
        ("read", "L_RD", r"lnk\inner.txt", &[]),
        ("write", "L_W", r"lnk\new.txt", &["N"]),
        ("list", "L_LS_W", "lnk", &[]),
        ("delete", "L_DEL", r"lnk\new.txt", &[]),
        ("rmdir", "L_RM_AGAIN", "lnk", &[]),
        ("list", "L_LS_GONE", "lnk", &[]),
        ("read", "L_RD_TARGET", r"tdir\inner.txt", &[]),
        // A workspace directory renamed away, and made again.
        ("rename", "R_MV", "old", &["@moved"]),
        ("list", "R_LS_OLD", "old", &[]),
        ("read", "R_RD_OLD", r"old\a.txt", &[]),
        ("list", "R_LS_MOVED", "moved", &[]),
        ("read", "R_RD_MOVED", r"moved\a.txt", &[]),
        ("list", "R_LS_MOVED_SUB", r"moved\sub", &[]),
        ("read", "R_RD_MOVED_SUB", r"moved\sub\b.txt", &[]),
        ("mkdir", "R_MK", "old", &[]),
        ("list", "R_LS_OLD_AGAIN", "old", &[]),
        ("read", "R_RD_OLD_AGAIN", r"old\a.txt", &[]),
        ("list", "R_LS_OLD_SUB", r"old\sub", &[]),
        ("rmdir", "R_RM", "old", &[]),
        // A workspace directory renamed onto one the session removed.
        ("delete", "O_DEL", r"dst\d.txt", &[]),
        ("rmdir", "O_RM", "dst", &[]),
        ("rename", "O_MV", "src", &["@dst"]),
        ("list", "O_LS", "dst", &[]),
        ("read", "O_RD", r"dst\s.txt", &[]),
        ("read", "O_RD_OLD", r"dst\d.txt", &[]),
        ("list", "O_LS_SRC", "src", &[]),
        // A workspace file renamed away.
        ("rename", "F_MV", "f.txt", &["@g.txt"]),
        ("read", "F_RD_OLD", "f.txt", &[]),
        ("read", "F_RD_NEW", "g.txt", &[]),
        // A name renamed away twice: the directory made in between moves too.
        ("rename", "C_MV", "twice", &["@twice2"]),
        ("mkdir", "C_MK", "twice", &[]),
        ("write", "C_W", r"twice\n.txt", &["N"]),
        ("rename", "C_MV_AGAIN", "twice", &["@twice3"]),
        ("list", "C_LS_TWICE2", "twice2", &[]),
        ("list", "C_LS_TWICE3", "twice3", &[]),
        ("list", "C_LS_TWICE", "twice", &[]),
        ("mkdir", "C_MK_AGAIN", "twice", &[]),
        ("list", "C_LS_TWICE_AGAIN", "twice", &[]),
        ("list", "LIST_RD", "", &[]),
    ];
    /// The MSYS2 part, run in `rd`.
    /// A listing is `$(ls -A <dir>)` unquoted: the shell joins its lines with
    /// spaces, with no formatting process of its own.
    const MSYS: &str = "mv m1 m2; echo MSYS_MV=$?; \
        echo MSYS_LS_M2=$(ls -A m2); \
        echo MSYS_LS_M2_D=$(ls -A m2/d); \
        ls m1 >/dev/null 2>&1; echo MSYS_LS_M1=$?; \
        mkdir m1; echo MSYS_MKDIR=$?; \
        echo MSYS_LS_M1_AGAIN=$(ls -A m1); \
        cat m1/x.txt >/dev/null 2>&1; echo MSYS_CAT_M1=$?; ";

    /// The files of the tree every run starts from, relative to `rd`.
    const TREE: &[(&str, &str)] = &[
        (r"tdir\inner.txt", "INNER"),
        (r"old\a.txt", "A"),
        (r"old\sub\b.txt", "B"),
        (r"src\s.txt", "S"),
        (r"dst\d.txt", "D"),
        ("f.txt", "F"),
        (r"twice\o.txt", "O"),
        (r"m1\x.txt", "X"),
        (r"m1\d\y.txt", "Y"),
    ];

    fn make_tree(rd: &std::path::Path) {
        for (file, content) in TREE {
            let file = rd.join(file);
            std::fs::create_dir_all(file.parent().expect("a tree file has a parent"))
                .expect("tree directory");
            std::fs::write(file, content).expect("tree file");
        }
        // A junction needs no privilege; `mklink /J` makes one without a
        // hand-built reparse buffer.
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let mut mklink = Command::new(PathBuf::from(system_root).join("System32").join("cmd.exe"));
        mklink.args(["/c", "mklink", "/J"]).arg(rd.join("lnk")).arg(rd.join("tdir"));
        let made = bounded_command::output_bounded(mklink);
        assert!(
            rd.join("lnk").join("inner.txt").is_file(),
            "mklink /J failed: {} {}",
            made.stdout,
            made.stderr
        );
    }

    /// The whole script on the tree at `rd`, with the probe at `probe`.
    fn script(probe: &std::path::Path, rd: &std::path::Path) -> String {
        let at = |rel: &str| -> String {
            let rel = rel.strip_prefix('@').unwrap_or(rel);
            let path = if rel.is_empty() {
                rd.to_path_buf()
            } else {
                rd.join(rel)
            };
            bash_single_quote(&path.to_string_lossy())
        };
        // Every probe call in one process: each is a single operation that
        // closes what it opens, and the branch state each one reads is the
        // daemon's, not the process's (`probe_batch_command`).
        let calls: Vec<Vec<String>> = STEPS
            .iter()
            .map(|(sub, key, rel, extra)| {
                let mut words = vec![sub.to_string(), key.to_string(), at(rel)];
                words.extend(extra.iter().map(|e| {
                    if e.starts_with('@') {
                        at(e)
                    } else {
                        bash_single_quote(e)
                    }
                }));
                words
            })
            .collect();
        format!(
            "P={probe}; {calls}cd {rd} && {{ {MSYS}}}; echo TAKEN_PROBE_DONE",
            calls = probe_batch_command(&calls),
            probe = bash_single_quote(&path_for_bash(probe)),
            rd = bash_single_quote(&path_for_bash(rd)),
        )
    }

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );

    // The host's answers, on a copy of the tree.
    let host_copy = tempfile::tempdir().expect("host copy");
    let host_rd = host_copy.path().join("rd");
    make_tree(&host_rd);
    let script_file = BashScript::new(&script(&probe, &host_rd));
    let mut cmd = Command::new(&bash);
    cmd.arg(script_file.file_arg());
    let host_output = bounded_command::output_bounded(cmd);
    assert!(
        host_output.stdout.contains("TAKEN_PROBE_DONE"),
        "{TEST}: the script did not complete on the host:\n{}\n{}",
        host_output.stdout,
        host_output.stderr
    );
    let host = drive_alias_results(&host_output.stdout);
    // The rule is stated against the host: a name made again is a new,
    // empty object, and a renamed directory has its contents at its new
    // name only.
    for (key, want) in [
        ("L_RM", "OK"),
        ("L_MK", "OK"),
        ("L_LS", "OK"),
        ("L_RD", "ERR:2"),
        ("L_LS_W", "OK:new.txt"),
        ("L_RM_AGAIN", "OK"),
        ("L_LS_GONE", "ERR:3"),
        ("L_RD_TARGET", "OK:INNER"),
        ("R_MV", "OK"),
        ("R_LS_OLD", "ERR:3"),
        ("R_RD_OLD", "ERR:3"),
        ("R_LS_MOVED", "OK:a.txt,sub"),
        ("R_RD_MOVED", "OK:A"),
        ("R_LS_MOVED_SUB", "OK:b.txt"),
        ("R_RD_MOVED_SUB", "OK:B"),
        ("R_MK", "OK"),
        ("R_LS_OLD_AGAIN", "OK"),
        ("R_RD_OLD_AGAIN", "ERR:2"),
        ("R_LS_OLD_SUB", "ERR:3"),
        ("R_RM", "OK"),
        ("O_MV", "OK"),
        ("O_LS", "OK:s.txt"),
        ("O_RD", "OK:S"),
        ("O_RD_OLD", "ERR:2"),
        ("O_LS_SRC", "ERR:3"),
        ("F_MV", "OK"),
        ("F_RD_OLD", "ERR:2"),
        ("F_RD_NEW", "OK:F"),
        ("C_LS_TWICE2", "OK:o.txt"),
        ("C_LS_TWICE3", "OK:n.txt"),
        ("C_LS_TWICE", "ERR:3"),
        ("C_LS_TWICE_AGAIN", "OK"),
        ("MSYS_MV", "0"),
        ("MSYS_LS_M1", "2"),
        ("MSYS_MKDIR", "0"),
        ("MSYS_CAT_M1", "1"),
    ] {
        assert_eq!(
            host.get(key).map(String::as_str),
            Some(want),
            "{TEST}: the host answered {key} unexpectedly: {host:?}"
        );
    }

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let rd = workspace.path().join("rd");
        make_tree(&rd);
        let script_file = BashScript::new(&script(&probe, &rd));
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let got = drive_alias_results(&output.stdout);
        let mut lines = Vec::new();
        if !output.stdout.contains("TAKEN_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        for (key, want) in &host {
            let cell = got.get(key).map(String::as_str).unwrap_or("<missing>");
            lines.push(format!("  {key}: host={want} sandbox={cell}"));
            if cell != want {
                violations.push(format!(
                    "({label}) {key}: the sandbox reports `{cell}`, the host `{want}`"
                ));
            }
        }

        // Nothing reached the host workspace: its tree and its junction are
        // as they were, and nothing the session made is there.
        for (file, content) in TREE {
            match std::fs::read_to_string(rd.join(file)) {
                Ok(text) if text == *content => {}
                other => violations.push(format!("({label}) the host's {file} changed: {other:?}")),
            }
        }
        match std::fs::read_to_string(rd.join("lnk").join("inner.txt")) {
            Ok(text) if text == "INNER" => {}
            other => violations.push(format!(
                "({label}) the host's junction lnk no longer reaches tdir: {other:?}"
            )),
        }
        for made in [
            "moved",
            r"dst\s.txt",
            "g.txt",
            "twice2",
            "twice3",
            "m2",
            r"lnk\new.txt",
        ] {
            if rd.join(made).exists() {
                violations.push(format!("({label}) {made} reached the host"));
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// **A call on a name that is not there says whether the name or the path to
/// it is missing, as on the host** (`Local-Sandboxing-on-Windows.md` § 1.2 —
/// the APIs that report on an operation answer as they would outside the
/// sandbox).
///
/// Windows resolves a path one component at a time and tells the two
/// failures apart: a missing last component is `ERROR_FILE_NOT_FOUND` (2) /
/// `STATUS_OBJECT_NAME_NOT_FOUND`, and a component before it that is missing
/// or is not a directory is `ERROR_PATH_NOT_FOUND` (3) /
/// `STATUS_OBJECT_PATH_NOT_FOUND`
/// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>,
/// "Return value"; <https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499->).
/// `FindFirstFileW` opens the directory part of its pattern, so a pattern in
/// a directory that is not there is `ERROR_PATH_NOT_FOUND`
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-findfirstfilew>).
/// Programs branch on the difference: `mkdir -p` creates the parents on
/// `ERROR_PATH_NOT_FOUND`, MSYS2/Cygwin turn the two into `ENOENT` and
/// `ENOTDIR`-like answers, build scripts tell "no such directory" from "no
/// such file".
///
/// The host workspace holds `rd\file.txt`, `rd\spare.txt` and
/// `rd\two\one.txt`. On an identical host copy and, in the session, on the
/// interpose transport (§ 5.8 map on) and the WinFsp transport, the same
/// sequence first removes `two` (its file, then itself) and creates the
/// directory `made` — so the branch holds a removed lower directory and a
/// directory of its own — and then runs `drive_alias_probe missing` (every
/// path-based call: `FindFirstFileW` on `<path>\*` and on `<path>`,
/// `GetFileAttributes{,Ex}W`, `CreateFileW(OPEN_EXISTING)`, `NtOpenFile`,
/// `NtQueryAttributesFile`, `RemoveDirectoryW`, `DeleteFileW`, `MoveFileExW`
/// from and to the name, `CreateDirectoryW`, `CreateFileW(CREATE_NEW)`,
/// `NtCreateFile(FILE_CREATE)`) on names whose last component is missing and
/// on names below a missing directory or below a file — in the lower layer,
/// in the removed directory, in the branch's own directory and at the
/// workspace root — and, for the calls that only look, on names beside the
/// workspace (read-only passthrough, served by the WinFsp adapter through
/// the § 5.8 map). Every answer must be the host's.
///
/// Measured on `origin/agents` ec3e088bb, both transports alike: 114 of the cells
/// differed from the host. A name below a missing directory reported a
/// missing *name* on every call (`ERR:2`, `0xc0000034`), and so did a
/// `FindFirstFileW` in a missing directory; a name below a file reported
/// `ERROR_DIRECTORY` or `STATUS_NOT_A_DIRECTORY` (and its
/// `FindFirstFileW` `ERROR_IO_DEVICE`); a host path beside the workspace
/// below a missing directory `ERR:2`; and `CreateFileW(CREATE_NEW)` /
/// `NtCreateFile(FILE_CREATE)` below a missing directory inside one the
/// session made *succeeded*, making the missing directory in the backstore
/// (issue `2026-10-06-listing-a-missing-workspace-directory-reports-file-not-found-not-path-not-found`, fixed in `9d939c3f7f`,
/// closed by this test's commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_missing_path_is_told_from_a_missing_name() {
    const TEST: &str = "a_missing_path_is_told_from_a_missing_name";
    /// The steps that shape the tree before the probes: (subcommand, key,
    /// path relative to the base).
    const SETUP: &[(&str, &str, &str)] = &[
        ("delete", "SETUP_DEL_ONE", r"rd\two\one.txt"),
        ("rmdir", "SETUP_RM_TWO", r"rd\two"),
        ("mkdir", "SETUP_MADE", r"rd\made"),
    ];
    /// The names probed: (key, path relative to the base). None exists.
    const CASES: &[(&str, &str)] = &[
        // The last component is missing.
        ("LEAF", r"rd\never"),
        // The removed lower directory itself.
        ("LEAF_REMOVED", r"rd\two"),
        ("LEAF_IN_MADE", r"rd\made\x.txt"),
        ("LEAF_TOP", "top-never"),
        // A component before the last is missing.
        ("PARENT", r"rd\never\x.txt"),
        ("PARENT_DEEP", r"rd\never\deeper\x.txt"),
        ("PARENT_REMOVED", r"rd\two\one.txt"),
        ("PARENT_IN_MADE", r"rd\made\gone\x.txt"),
        ("PARENT_TOP", r"top-never\x.txt"),
        // A component before the last is a file.
        ("UNDER_FILE", r"rd\file.txt\x"),
        ("UNDER_FILE_DEEP", r"rd\file.txt\x\y"),
        // Outside the workspace, on the same drive: `@out` is a name beside
        // the workspace directory that does not exist.
        ("OUT_LEAF", "@out"),
        ("OUT_PARENT", r"@out\x.txt"),
    ];
    /// The calls compared for the `OUT_` cases: those that only look. A host
    /// path outside the workspace is read-only passthrough in the session
    /// (§ 5.2), so a call that would change it is denied there by design.
    const LOOKUPS: &[&str] = &[
        "FIND_IN",
        "FIND",
        "ATTRS",
        "ATTRS_EX",
        "OPEN",
        "NT_OPEN",
        "NT_OPEN_DIR",
        "NT_ATTRS",
    ];

    /// The tree every run starts from, under `base`.
    fn make_tree(base: &std::path::Path) {
        std::fs::create_dir_all(base.join(r"rd\two")).expect("tree directory");
        for (file, content) in [
            (r"rd\file.txt", "FILE"),
            (r"rd\spare.txt", "SPARE"),
            (r"rd\two\one.txt", "ONE"),
        ] {
            std::fs::write(base.join(file), content).expect("tree file");
        }
    }

    /// The probe invocations, in order, on the tree under `base`.
    fn invocations(base: &std::path::Path) -> Vec<Vec<String>> {
        let out = {
            let name = base.file_name().expect("base name").to_string_lossy();
            base.with_file_name(format!("{name}-never"))
        };
        let at = |rel: &str| match rel.strip_prefix("@out") {
            Some(rest) => format!("{}{rest}", out.display()),
            None => base.join(rel).to_string_lossy().into_owned(),
        };
        let mut calls: Vec<Vec<String>> = SETUP
            .iter()
            .map(|(sub, key, rel)| vec![sub.to_string(), key.to_string(), at(rel)])
            .collect();
        calls.extend(CASES.iter().map(|(key, rel)| {
            vec![
                "missing".to_string(),
                key.to_string(),
                at(rel),
                at(r"rd\spare.txt"),
            ]
        }));
        calls
    }

    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );

    // The host's answers, on a copy of the tree.
    let host_copy = tempfile::tempdir().expect("host copy");
    make_tree(host_copy.path());
    let mut host = std::collections::BTreeMap::new();
    for call in invocations(host_copy.path()) {
        let args: Vec<&std::ffi::OsStr> = call.iter().map(std::ffi::OsStr::new).collect();
        host.extend(host_probe_report(&args));
    }
    // The rule is stated against the host: the matrix must hold both
    // answers there, on every route a program takes.
    for (key, want) in [
        ("SETUP_RM_TWO", "OK"),
        ("SETUP_MADE", "OK"),
        ("LEAF_ATTRS", "ERR:2"),
        ("LEAF_OPEN", "ERR:2"),
        ("LEAF_NT_OPEN", "ERR:0xc0000034"),
        ("LEAF_FIND_IN", "ERR:3"),
        ("LEAF_FIND", "ERR:2"),
        ("LEAF_MKDIR", "OK"),
        ("PARENT_ATTRS", "ERR:3"),
        ("PARENT_OPEN", "ERR:3"),
        ("PARENT_NT_OPEN", "ERR:0xc000003a"),
        ("PARENT_FIND_IN", "ERR:3"),
        ("PARENT_DELETE", "ERR:3"),
        ("PARENT_RMDIR", "ERR:3"),
        ("PARENT_MOVE_FROM", "ERR:3"),
        ("PARENT_MOVE_TO", "ERR:3"),
        ("PARENT_MKDIR", "ERR:3"),
        ("PARENT_CREATE_NEW", "ERR:3"),
        ("PARENT_NT_CREATE", "ERR:0xc000003a"),
        ("UNDER_FILE_ATTRS", "ERR:3"),
        ("UNDER_FILE_NT_OPEN", "ERR:0xc000003a"),
    ] {
        assert_eq!(
            host.get(key).map(String::as_str),
            Some(want),
            "{TEST}: the host answered {key} unexpectedly: {host:?}"
        );
    }

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        make_tree(workspace.path());
        let calls: String = invocations(workspace.path())
            .iter()
            .map(|call| {
                let quoted: Vec<String> = call.iter().map(|a| bash_single_quote(a)).collect();
                format!("\"$P\" {}; ", quoted.join(" "))
            })
            .collect();
        let script = format!(
            "P={probe}; {calls}echo MISSING_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let got = drive_alias_results(&output.stdout);
        let mut lines = Vec::new();
        if !output.stdout.contains("MISSING_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        for (key, want) in &host {
            let cell = got.get(key).map(String::as_str).unwrap_or("<missing>");
            lines.push(format!("  {key}: host={want} sandbox={cell}"));
            let compared = match key.strip_prefix("OUT_") {
                Some(rest) => LOOKUPS
                    .iter()
                    .any(|call| rest.strip_suffix(call).is_some_and(|case| case.ends_with('_'))),
                None => true,
            };
            if compared && cell != want {
                violations.push(format!(
                    "({label}) {key}: the sandbox reports `{cell}`, the host `{want}`"
                ));
            }
        }

        // Nothing reached the host workspace.
        for file in [r"rd\file.txt", r"rd\spare.txt", r"rd\two\one.txt"] {
            if !workspace.path().join(file).is_file() {
                violations.push(format!("({label}) the host's {file} is gone"));
            }
        }
        if workspace.path().join(r"rd\made").exists() {
            violations.push(format!("({label}) rd\\made reached the host"));
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// **A session whose roots span two drives runs like a single-drive one.**
///
/// `Local-Sandboxing-on-Windows.md` § 5.8 redirects every drive a session's
/// `--mount-rw`, `--overlay` or `--blacklist` roots are on, not only the
/// workspace's, and every redirected drive is served by a view that passes
/// that drive's non-workspace paths through to it (§ 5.2 row 3) — the
/// operating system's image directories included (§ 5.9). Until 2026-10-03
/// every extra drive was pointed at the branch root, which passes through to
/// the **workspace's** drive, so with the workspace on `D:` and a root on `C:`,
/// `C:\Windows\System32\…` resolved to `D:\Windows\System32\…` and not even
/// `cmd.exe` could start (`STATUS_DLL_NOT_FOUND`, `0xC0000135`).
///
/// Measured here, in the rows the issue measured
/// (issue `2026-10-03-a-sandbox-whose-roots-span-two-drives-cannot-start-any-process`, fixed in `6821df5c77`,
/// closed by this test's commit):
///
///  * the workspace on the suite's drive, a carve-out and a blacklist root on
///    a second drive, on the interpose transport (§ 5.8 map on) and the WinFsp
///    transport; and the workspace on the second drive with the roots on the
///    suite's — a `bash` runs, starts `cmd.exe`, and the probe sees each class
///    on the second drive as it is on one drive: the carve-out is written on
///    the host, the blacklisted file is denied, an undeclared directory is
///    readable and not writable, and a workspace write stays in the branch;
///  * `--blacklist` alone on the second drive, with `cmd.exe` as the
///    top-level program.
///
/// The second drive is a per-user temp directory created and removed by the
/// test (`temp_root_off_drive`); on a single-drive machine the test records a
/// skip.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_roots_on_two_drives_run_like_one() {
    const TEST: &str = "roots_on_two_drives_run_like_one";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let suite_drive_dir = std::env::temp_dir();
    let Some(second) = temp_root_off_drive(&suite_drive_dir) else {
        skip(
            TEST,
            "no per-user temp directory on a drive other than the suite's",
        );
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let cmd_exe = PathBuf::from(&system_root).join("System32").join("cmd.exe");
    let q = |v: &str| bash_single_quote(v);

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, workspace_in, roots_in) in [
        (
            "interpose/workspace-first-roots-second",
            "agentharborfs-interpose",
            None,
            Some(second.as_path()),
        ),
        (
            "winfsp/workspace-first-roots-second",
            "agentharborfs-winfsp",
            None,
            Some(second.as_path()),
        ),
        (
            "interpose/workspace-second-roots-first",
            "agentharborfs-interpose",
            Some(second.as_path()),
            None,
        ),
    ] {
        let fixture = drive_alias_fixture(workspace_in, roots_in);
        let (ws_drive, roots_drive) = (
            drive_letter_of(fixture.workspace.path()),
            drive_letter_of(fixture.carveout.path()),
        );
        assert!(
            ws_drive.is_some() && roots_drive.is_some() && ws_drive != roots_drive,
            "({label}) the fixture must span two drives: workspace {} ({ws_drive:?}), \
             roots {} ({roots_drive:?})",
            fixture.workspace.path().display(),
            fixture.carveout.path().display()
        );
        let ws = fixture.workspace.path().to_string_lossy().to_string();
        let bl = fixture.blacklist.path().to_string_lossy().to_string();
        let carve = fixture.carveout.path().to_string_lossy().to_string();
        let ro = fixture.readonly.path().to_string_lossy().to_string();
        let script = format!(
            "P={probe}; \
             MSYS2_ARG_CONV_EXCL='*' {cmd} /c echo TWO_DRIVE_CMD_OK; echo \"CMD_RC=$?\"; \
             \"$P\" write CARVE {carve_file} CARVE; \
             \"$P\" read BL {bl_secret}; \
             \"$P\" read RO_READ {ro_seed}; \
             \"$P\" write RO_WRITE {ro_w} RO; \
             \"$P\" write WS_WRITE {ws_file} WS; \"$P\" read WS_READ {ws_file}; \
             echo TWO_DRIVE_PROBE_DONE",
            probe = q(&path_for_bash(&probe)),
            cmd = q(&path_for_bash(&cmd_exe)),
            carve_file = q(&format!(r"{carve}\from_sandbox.txt")),
            bl_secret = q(&format!(r"{bl}\secret.txt")),
            ro_seed = q(&format!(r"{ro}\seed.txt")),
            ro_w = q(&format!(r"{ro}\w.txt")),
            ws_file = q(&format!(r"{ws}\from_sandbox.txt")),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(fixture.carveout.path())
            .arg("--blacklist")
            .arg(fixture.blacklist.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(fixture.workspace.path());
        if provider == "agentharborfs-interpose" {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", "1");
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let results = drive_alias_results(&output.stdout);
        let get = |k: &str| results.get(k).cloned().unwrap_or_else(|| "<missing>".into());
        let mut v: Vec<String> = Vec::new();
        if output.status_code != Some(0) {
            v.push(format!(
                "({label}) the sandbox exited {:?}; 0xC0000135 (-1073741515) is \
                 STATUS_DLL_NOT_FOUND, the first process dying in the loader",
                output.status_code
            ));
        }
        for marker in ["TWO_DRIVE_CMD_OK", "TWO_DRIVE_PROBE_DONE"] {
            if !output.stdout.contains(marker) {
                v.push(format!("({label}) `{marker}` was not printed"));
            }
        }
        for (key, want) in [
            ("CMD_RC", "0"),
            ("CARVE", "OK"),
            ("BL", "ERR:5"),
            ("RO_READ", "OK:RO"),
            ("RO_WRITE", "ERR:5"),
            ("WS_WRITE", "OK"),
            ("WS_READ", "OK:WS"),
        ] {
            let got = get(key);
            if got != want {
                v.push(format!("({label}) {key}: expected `{want}`, got `{got}`"));
            }
        }
        match std::fs::read_to_string(fixture.carveout.path().join("from_sandbox.txt")) {
            Ok(body) if body == "CARVE" => {}
            other => v.push(format!(
                "({label}) the carve-out write did not land on the host: {other:?}"
            )),
        }
        if fixture.readonly.path().join("w.txt").exists() {
            v.push(format!(
                "ISOLATION VIOLATION ({label}): {ro}\\w.txt was written on the host"
            ));
        }
        if fixture.workspace.path().join("from_sandbox.txt").exists() {
            v.push(format!(
                "ISOLATION VIOLATION ({label}): the workspace write reached the host"
            ));
        }
        if output.stdout.contains(DRIVE_ALIAS_SECRET) {
            v.push(format!(
                "SECURITY ({label}): the blacklisted file's contents leaked"
            ));
        }
        contexts.push(format!(
            "[{label}] workspace {ws}, roots on {roots_drive:?}, exit {:?}, capture: {}",
            output.status_code,
            capture.display()
        ));
        violations.extend(v);
    }

    // The issue's `--blacklist`-only row, with `cmd.exe` itself as the
    // top-level program.
    {
        let label = "interpose/blacklist-only/cmd";
        let fixture = drive_alias_fixture(None, Some(second.as_path()));
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", "agentharborfs-interpose"])
            .arg("--blacklist")
            .arg(fixture.blacklist.path())
            .arg("--")
            .arg(&cmd_exe)
            .args(["/c", "echo", "TWO_DRIVE_TOP_LEVEL_CMD_OK"])
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", "1")
            .current_dir(fixture.workspace.path());
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        if output.status_code != Some(0) || !output.stdout.contains("TWO_DRIVE_TOP_LEVEL_CMD_OK") {
            violations.push(format!(
                "({label}) `cmd.exe` did not run: exit {:?}",
                output.status_code
            ));
        }
        contexts.push(format!("[{label}] capture: {}", capture.display()));
    }

    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// One file [`e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host`]
/// replaces: its probe label and name, the attributes it starts with (beyond
/// `FILE_ATTRIBUTE_ARCHIVE`, which a written file has), how it is replaced
/// (a `drive_alias_probe replace` disposition) and the attributes the
/// replacing open names.
struct ReplaceCase {
    label: &'static str,
    name: &'static str,
    initial: u32,
    how: &'static str,
    requested: u32,
}

const ATTR_HIDDEN: u32 = 0x2;
const ATTR_ARCHIVE: u32 = 0x20;
const ATTR_NORMAL: u32 = 0x80;
const ATTR_TEMPORARY: u32 = 0x100;
const ATTR_NOT_CONTENT_INDEXED: u32 = 0x2000;

/// Every overwriting disposition, the replace-or-merge attribute rule
/// (`FILE_SUPERSEDE` replaces, `FILE_OVERWRITE{,_IF}` merge) and the refusal
/// to replace a hidden file with an open that does not name it hidden.
const REPLACE_CASES: [ReplaceCase; 7] = [
    ReplaceCase {
        label: "CA",
        name: "ca.txt",
        initial: 0,
        how: "CREATE_ALWAYS",
        requested: ATTR_NORMAL,
    },
    ReplaceCase {
        label: "TE",
        name: "te.txt",
        initial: 0,
        how: "TRUNCATE_EXISTING",
        requested: ATTR_NORMAL,
    },
    ReplaceCase {
        label: "SS",
        name: "ss.txt",
        initial: 0,
        how: "SUPERSEDE",
        requested: ATTR_NORMAL,
    },
    ReplaceCase {
        label: "MERGE",
        name: "merge.txt",
        initial: ATTR_NOT_CONTENT_INDEXED,
        how: "CREATE_ALWAYS",
        requested: ATTR_TEMPORARY,
    },
    ReplaceCase {
        label: "REPLACE",
        name: "replace.txt",
        initial: ATTR_NOT_CONTENT_INDEXED,
        how: "SUPERSEDE",
        requested: ATTR_TEMPORARY,
    },
    ReplaceCase {
        label: "HIDDEN",
        name: "hidden.txt",
        initial: ATTR_HIDDEN,
        how: "CREATE_ALWAYS",
        requested: ATTR_NORMAL,
    },
    ReplaceCase {
        label: "HIDDEN_NAMED",
        name: "hidden-named.txt",
        initial: ATTR_HIDDEN,
        how: "CREATE_ALWAYS",
        requested: ATTR_HIDDEN,
    },
];

/// What every replaced file holds before the replacement: longer than what
/// replaces it, so a replacement that does not truncate shows.
const REPLACE_OLD: &str = "OLD-CONTENT-LONGER-THAN-ITS-REPLACEMENT";

/// `GetFileAttributesW`, or `None` when it fails.
fn host_attributes(path: &std::path::Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    (attrs != INVALID_FILE_ATTRIBUTES).then_some(attrs)
}

/// Populate `dir` with every [`REPLACE_CASES`] file and `cmd.txt`, each
/// holding [`REPLACE_OLD`] with its initial attributes.
fn replace_fixture_dir(dir: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
    std::fs::create_dir_all(dir).expect("replace fixture dir");
    std::fs::write(dir.join("cmd.txt"), REPLACE_OLD).expect("seed cmd.txt");
    for case in &REPLACE_CASES {
        let path = dir.join(case.name);
        std::fs::write(&path, REPLACE_OLD).expect("seed");
        if case.initial != 0 {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is NUL-terminated and outlives the call.
            let ok = unsafe { SetFileAttributesW(wide.as_ptr(), case.initial | ATTR_ARCHIVE) };
            assert_ne!(ok, 0, "SetFileAttributesW {}", path.display());
        }
    }
}

/// `cmd.exe /c "echo CMD> <file>"` on the host: the redirection replaces the
/// existing file with `CREATE_ALWAYS`.
fn host_cmd_echo_into(cmd_exe: &std::path::Path, file: &std::path::Path) -> Option<i32> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(cmd_exe);
    cmd.raw_arg(format!("/c \"echo CMD> {}\"", file.display()));
    bounded_command::output_bounded(cmd).status_code
}

/// **Replacing an existing file in the sandbox behaves as it does on the
/// host** (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.2).
///
/// An open of an existing file with an overwriting disposition —
/// `CreateFileW`'s `CREATE_ALWAYS` (which `cmd`'s `>` uses) and
/// `TRUNCATE_EXISTING`, `NtCreateFile`'s `FILE_SUPERSEDE` — is served by the
/// WinFsp adapter as `Open` followed by `Overwrite`. The adapter implemented
/// no `Overwrite`, so every such open of a file it served failed
/// `ERROR_INVALID_FUNCTION` ("Incorrect function.")
/// (issue `2026-10-05-replacing-a-file-the-winfsp-adapter-serves-fails-with-incorrect-function`, fixed in `73213bebfe`,
/// closed by this test's commit).
///
/// On the interpose transport (§ 5.8 map on) and the WinFsp transport, the
/// probe replaces each [`REPLACE_CASES`] file, and runs `cmd /c "echo CMD>
/// cmd.txt"`, in a workspace directory, a `--mount-rw` carve-out and a
/// read-only directory; the host does the same to an identical directory.
/// Required:
///
///  * workspace and carve-out: each replacement reports what the host's
///    reports — the open's result (`ERROR_ALREADY_EXISTS` for
///    `CREATE_ALWAYS`, `FILE_SUPERSEDED`, the refusal of a hidden file
///    replaced without naming it hidden), the content left and that the file
///    is still the one it was; `cmd`'s redirection succeeds and leaves what
///    it leaves on the host. A workspace object is the shim's, not the
///    adapter's, and every one of its answers is compared too (since
///    2026-10-06 the hidden file replaced without naming it hidden as
///    well);
///  * the carve-out's host files end as the host's own replaced files do,
///    attributes included (replace or merge);
///  * read-only directory: every replacement is denied (`ERROR_ACCESS_DENIED`,
///    `STATUS_ACCESS_DENIED` for `NtCreateFile`), and the host files are
///    untouched, as are the workspace's.
///
/// The attributes the sandbox then reports for each file are the host's
/// (replaced or merged as there; a read-only file's untouched). Until
/// 2026-10-06 they were printed, not compared: a passthrough object reported
/// `FILE_ATTRIBUTE_ARCHIVE` and a workspace object `FILE_ATTRIBUTE_NORMAL`
/// whatever the file's were, and a hidden workspace file was replaced by an
/// open that did not name it hidden, which the host refuses
/// (issue `2026-10-05-sandboxed-files-report-synthetic-attributes`, fixed in `9c0e2bd2d1`).
///
/// Measured before the fix (9f1dbaff9, both transports): in the
/// carve-out `CREATE_ALWAYS` and `cmd`'s `>` failed `ERROR_INVALID_FUNCTION`
/// and `FILE_SUPERSEDE` `STATUS_INVALID_DEVICE_REQUEST`, leaving every file
/// unchanged; `TRUNCATE_EXISTING` worked; the read-only directory denied
/// every replacement and the workspace replaced its files.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host() {
    const TEST: &str = "replacing_a_file_behaves_as_on_the_host";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let cmd_exe = PathBuf::from(system_root).join("System32").join("cmd.exe");

    // The host's answers, from an identical directory.
    let host_scratch = tempfile::tempdir().expect("host scratch");
    let host_dir = host_scratch.path().join("rp");
    replace_fixture_dir(&host_dir);
    let mut host = std::collections::BTreeMap::new();
    for case in &REPLACE_CASES {
        let path = host_dir.join(case.name);
        let key = format!("HOST_{}", case.label);
        let requested = format!("{:x}", case.requested);
        let args: [&std::ffi::OsStr; 6] = [
            "replace".as_ref(),
            key.as_ref(),
            path.as_os_str(),
            case.how.as_ref(),
            requested.as_ref(),
            "NEW".as_ref(),
        ];
        host.extend(host_probe_report(&args));
        host.insert(
            format!("HOST_{}_FINAL_ATTRS", case.label),
            format!("{:?}", host_attributes(&path)),
        );
    }
    let host_cmd_rc = host_cmd_echo_into(&cmd_exe, &host_dir.join("cmd.txt"));
    let host_cmd_data = std::fs::read_to_string(host_dir.join("cmd.txt")).unwrap_or_default();

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let carveout = tempfile::tempdir().expect("carve-out");
        let readonly = tempfile::tempdir().expect("read-only dir");
        // (key, directory, does the class replace as the host does?)
        let dirs: [(&str, PathBuf, bool); 3] = [
            ("WS", workspace.path().join("rp"), true),
            ("CARVE", carveout.path().join("rp"), true),
            ("RO", readonly.path().join("rp"), false),
        ];
        for (_, dir, _) in &dirs {
            replace_fixture_dir(dir);
        }
        let q = |p: &std::path::Path| bash_single_quote(&p.to_string_lossy());
        let mut script = format!(
            "P={probe}; C={cmd}; ",
            probe = bash_single_quote(&path_for_bash(&probe)),
            cmd = bash_single_quote(&path_for_bash(&cmd_exe)),
        );
        for (key, dir, _) in &dirs {
            for case in &REPLACE_CASES {
                script.push_str(&format!(
                    "\"$P\" replace {key}_{label} {path} {how} {requested:x} NEW; ",
                    label = case.label,
                    path = q(&dir.join(case.name)),
                    how = case.how,
                    requested = case.requested,
                ));
            }
            // MSYS2 rewrites an argument starting with `/`, hence the
            // exclusion; `cmd` strips the quotes MSYS2 puts around the
            // command.
            script.push_str(&format!(
                "MSYS2_ARG_CONV_EXCL='*' \"$C\" /c {echo}; echo \"{key}_CMD_RC=$?\"; \
                 \"$P\" read {key}_CMD_DATA {path}; ",
                echo = bash_single_quote(&format!("echo CMD> {}", dir.join("cmd.txt").display())),
                path = q(&dir.join("cmd.txt")),
            ));
        }
        script.push_str("echo REPLACE_PROBE_DONE");

        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(carveout.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("REPLACE_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        let got = |name: &str| sandboxed.get(name).map(String::as_str).unwrap_or("<missing>");
        let mut lines = Vec::new();
        for (key, dir, as_on_host) in &dirs {
            for case in &REPLACE_CASES {
                for suffix in ["", "_WRITE", "_DATA", "_SAME", "_ATTRS"] {
                    let name = format!("{key}_{}{suffix}", case.label);
                    let want = host
                        .get(&format!("HOST_{}{suffix}", case.label))
                        .map(String::as_str)
                        .unwrap_or("<missing>");
                    lines.push(format!("  {name}: host={want} sandbox={}", got(&name)));
                    if *as_on_host {
                        if got(&name) != want {
                            violations.push(format!(
                                "({label}) {name}: the sandbox reports `{}`, the host `{want}`",
                                got(&name)
                            ));
                        }
                        continue;
                    }
                    // Read-only: denied, and nothing changed — the file has
                    // the attributes it started with.
                    let ok = match suffix {
                        "" => matches!(got(&name), "ERR:5" | "ERR:0xc0000022"),
                        "_DATA" => got(&name) == format!("OK:{REPLACE_OLD}"),
                        "_ATTRS" => got(&name) == format!("OK:{:#x}", case.initial | ATTR_ARCHIVE),
                        _ => true,
                    };
                    if !ok {
                        violations.push(format!(
                            "({label}) {name}: a read-only object reports `{}`",
                            got(&name)
                        ));
                    }
                }
                // What is left on the host.
                let path = dir.join(case.name);
                let content = std::fs::read_to_string(&path).unwrap_or_default();
                let attrs = format!("{:?}", host_attributes(&path));
                let (want_content, want_attrs) = if *key == "CARVE" {
                    (
                        std::fs::read_to_string(host_dir.join(case.name)).unwrap_or_default(),
                        host.get(&format!("HOST_{}_FINAL_ATTRS", case.label))
                            .cloned()
                            .unwrap_or_default(),
                    )
                } else {
                    (
                        REPLACE_OLD.to_string(),
                        format!("{:?}", Some(case.initial | ATTR_ARCHIVE)),
                    )
                };
                if (content.as_str(), attrs.as_str())
                    != (want_content.as_str(), want_attrs.as_str())
                {
                    violations.push(format!(
                        "({label}) {key} {}: the host file holds {content:?} with attributes \
                         {attrs}, expected {want_content:?} with {want_attrs}",
                        case.name
                    ));
                }
            }
            // `cmd`'s redirection.
            let rc = got(&format!("{key}_CMD_RC")).to_string();
            let data = got(&format!("{key}_CMD_DATA")).to_string();
            lines.push(format!(
                "  {key}_CMD: host rc={host_cmd_rc:?} data={host_cmd_data:?}; sandbox rc={rc} data={data}"
            ));
            let (want_rc, want_data) = if *as_on_host {
                (
                    host_cmd_rc.map_or_else(|| "<none>".to_string(), |c| c.to_string()),
                    format!("OK:{}", host_cmd_data.trim_end()),
                )
            } else {
                ("1".to_string(), format!("OK:{REPLACE_OLD}"))
            };
            if (rc.as_str(), data.as_str()) != (want_rc.as_str(), want_data.as_str()) {
                violations.push(format!(
                    "({label}) {key}_CMD: `cmd /c \"echo CMD> cmd.txt\"` exited {rc} leaving \
                     `{data}`; expected {want_rc} leaving `{want_data}`"
                ));
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// Every disposition [`e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host`]
/// opens with (`drive_alias_probe open`): the five of `CreateFileW` and the
/// six of `NtCreateFile`.
const OPEN_DISPOSITIONS: [&str; 11] = [
    "CREATE_NEW",
    "CREATE_ALWAYS",
    "OPEN_EXISTING",
    "OPEN_ALWAYS",
    "TRUNCATE_EXISTING",
    "FILE_SUPERSEDE",
    "FILE_OPEN",
    "FILE_CREATE",
    "FILE_OPEN_IF",
    "FILE_OVERWRITE",
    "FILE_OVERWRITE_IF",
];

/// What a file [`e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host`]
/// opens is before the open: `HOST`, in the directory before the sandbox
/// starts (in the workspace, an object of the host workspace the branch has
/// not touched); `BRANCH`, written by the sandboxed program just before the
/// open (in the workspace, an object of the branch); `NONE`, missing.
const OPEN_STATES: [&str; 3] = ["HOST", "BRANCH", "NONE"];

/// The file of disposition `how` in state `state`.
fn open_case_file(how: &str, state: &str) -> String {
    format!("{}-{}.txt", how.to_lowercase(), state.to_lowercase())
}

/// **An open reports what it did as it does on the host**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency).
///
/// `CreateFileW` tells its caller whether `CREATE_ALWAYS` and `OPEN_ALWAYS`
/// found the file — the last-error value is `ERROR_ALREADY_EXISTS` (183)
/// when it did and 0 when the call created it
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>)
/// — and `NtCreateFile` says in `IoStatusBlock.Information` whether it
/// superseded, opened, created or overwrote the file
/// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>).
/// Programs use these to tell "created" from "replaced".
///
/// On the interpose transport (§ 5.8 map on) and the WinFsp transport, the
/// probe opens a file with every [`OPEN_DISPOSITIONS`] disposition in every
/// [`OPEN_STATES`] state, in a workspace directory and in a `--mount-rw`
/// carve-out; the host does the same in an identical directory. Required:
/// each open reports exactly what the host's reports — success with the same
/// last-error value or `Information`, or failure with the same code.
///
/// Measured before the fix (`origin/agents` b079d924c, both transports, 20
/// violations each): in the workspace every successful `NtCreateFile`
/// reported `FILE_OPENED`, a successful `CreateFileW` left the last-error
/// value 0, never `ERROR_ALREADY_EXISTS` (the shim set none), and
/// `CREATE_NEW` of an existing file failed 183 instead of 80
/// (issue `2026-10-05-replacing-a-workspace-file-reports-a-new-file`, fixed in `ec3e088bb3`,
/// closed by this test's commit); in the carve-out an exclusive create of
/// an existing file (`CREATE_NEW`, `FILE_CREATE`) succeeded (0,
/// `FILE_CREATED`): the WinFsp adapter's `Create` opened it truncated.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host() {
    const TEST: &str = "an_open_reports_what_it_did_as_on_the_host";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let seed = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir).expect("open fixture dir");
        for how in OPEN_DISPOSITIONS {
            std::fs::write(dir.join(open_case_file(how, "HOST")), "HOST").expect("seed");
        }
    };

    // `drive_alias_probe open`'s arguments for the whole matrix in `dir`,
    // keyed `<key>_<how>_<state>`; a `BRANCH` file is written just before it
    // is opened. One probe process per directory: a sandboxed process costs
    // far more to start than its opens (one process per open made the test
    // run past its time budget on a loaded host).
    let matrix = |key: &str, dir: &str| -> Vec<String> {
        let mut args = vec!["open".to_string()];
        for how in OPEN_DISPOSITIONS {
            for state in OPEN_STATES {
                let path = format!(r"{dir}\{}", open_case_file(how, state));
                if state == "BRANCH" {
                    args.extend([format!("{key}_SEED"), path.clone(), "WRITE".to_string()]);
                }
                args.extend([format!("{key}_{how}_{state}"), path, how.to_string()]);
            }
        }
        args
    };

    // The host's answers, from an identical directory.
    let host_scratch = tempfile::tempdir().expect("host scratch");
    let host_dir = host_scratch.path().join("op");
    seed(&host_dir);
    let host_args = matrix("HOST", &host_dir.to_string_lossy());
    let host_args: Vec<&std::ffi::OsStr> = host_args.iter().map(AsRef::as_ref).collect();
    let host = host_probe_report(&host_args);

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let carveout = tempfile::tempdir().expect("carve-out");
        let dirs: [(&str, PathBuf); 2] = [
            ("WS", workspace.path().join("op")),
            ("CARVE", carveout.path().join("op")),
        ];
        // Each file is named `"$D\<file>"` — the directory once per class —
        // to keep the script well under the 32 767 characters of a Windows
        // command line.
        let mut script = format!("P={}; ", bash_single_quote(&path_for_bash(&probe)));
        for (key, dir) in &dirs {
            seed(dir);
            script.push_str(&format!(
                "D={}; \"$P\"",
                bash_single_quote(&dir.to_string_lossy())
            ));
            for arg in matrix(key, "$D") {
                script.push_str(&format!(" \"{arg}\""));
            }
            script.push_str("; ");
        }
        script.push_str("echo OPEN_PROBE_DONE");

        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(carveout.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("OPEN_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        let mut lines = Vec::new();
        for (key, _) in &dirs {
            for how in OPEN_DISPOSITIONS {
                for state in OPEN_STATES {
                    let want = host
                        .get(&format!("HOST_{how}_{state}"))
                        .map(String::as_str)
                        .unwrap_or("<missing>");
                    let name = format!("{key}_{how}_{state}");
                    let got = sandboxed.get(&name).map(String::as_str).unwrap_or("<missing>");
                    lines.push(format!("  {name}: host={want} sandbox={got}"));
                    if got != want {
                        violations.push(format!(
                            "({label}) {name}: the sandbox reports `{got}`, the host `{want}`"
                        ));
                    }
                }
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The C runtimes and open entry points `drive_alias_probe crt` calls.
const CRT_RUNTIMES: [&str; 2] = ["MSVCRT", "UCRT"];
const CRT_OPEN_ENTRIES: [&str; 8] = [
    "OPEN", "WOPEN", "SOPEN", "WSOPEN", "SOPEN_S", "WSOPEN_S", "FOPEN", "WFOPEN",
];

/// **A workspace object opened through any C runtime entry point is the
/// open the runtime makes outside the sandbox**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8 "File
/// identity").
///
/// Programs open files through their C runtime as often as through
/// `CreateFileW`: MinGW programs (Git for Windows among them) through
/// msvcrt.dll, MSVC programs through the UCRT. On the interpose transport
/// (§ 5.8 map on) and the WinFsp transport, `drive_alias_probe crt` opens an
/// unmodified workspace file, a directory, a name under a missing directory
/// and new files through msvcrt.dll's and the UCRT's `_open`, `_wopen`,
/// `_sopen`, `_wsopen`, `_sopen_s`, `_wsopen_s`, `fopen` and `_wfopen`
/// (msvcrt.dll loaded before the interpose shim initializes, as in a MinGW
/// program). Required:
///
///  * every handle on the unmodified file reports the identity a
///    `CreateFileW` handle on it reports in the same process — its host
///    file's (§ 5.8 "File identity") — and the host's own run agrees;
///  * everything else the probe reports matches the host's answers from an
///    identical directory: whether each open succeeds, a failure's `errno`,
///    `_doserrno` and last-error value, the last-error value an
///    `OPEN_ALWAYS` success leaves, whether the handle is inheritable, and
///    what is left of a new file once it is closed: one created with `pmode`
///    `_S_IREAD` is read-only, one opened `_O_TEMPORARY` (`fopen`'s `D`) is
///    gone, one opened `_O_SHORT_LIVED` (`T`) is `FILE_ATTRIBUTE_TEMPORARY`;
///  * nothing the session creates reaches the host workspace.
///
/// The same holds for every directory and file-management entry of both
/// runtimes (`drive_alias_probe crt`, `crt_manage`): `_mkdir`, `_rmdir`,
/// `_unlink`, `remove`, `rename`, `_chmod`, `_access` and the `stat` family,
/// narrow and wide, each on a fresh directory the probe makes — the result,
/// `errno`, `_doserrno` and last-error value of every case, and the
/// attributes of every name and the directory's listing afterwards — but for
/// the cells [`crt_known_gap`] attributes to defects recorded as issues,
/// which are listed and must keep differing until their issue is closed.
///
/// Until 2026-10-07 msvcrt.dll's `_mkdir` and `_wmkdir` were hooked and sent
/// to the daemon by a route of their own, which reported a missing parent as
/// `errno` 65538 (the wire-only `PATH_NOT_FOUND_ERRNO`) and set neither
/// `_doserrno` nor the last-error value
/// (issue `2026-10-07-a-workspace-directory-made-through-msvcrt-mkdir-reports-a-wire-only-errno`, fixed in `a484de5629`,
/// closed by the commit that removed them; 6 cells per transport).
///
/// Until this test's commit msvcrt.dll's `_open` and `_wopen` reached the
/// daemon through a route of their own, which reported the backstore copy's
/// identity, created read-only files writable, kept `_O_TEMPORARY` files and
/// dropped `_O_SHORT_LIVED`, opened a directory, set neither `_doserrno` nor
/// the last-error value, and gave a missing directory the wire-only errno
/// `0x10002`
/// (issue `2026-10-06-a-workspace-file-opened-through-msvcrt-reports-its-backstore-copys-identity`, fixed in `02611dea4f`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_crt_open_is_the_open_it_makes_on_the_host() {
    const TEST: &str = "a_crt_open_is_the_open_it_makes_on_the_host";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let seed = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir.join("sub")).expect("crt fixture dir");
        std::fs::write(dir.join("one.txt"), "ONE").expect("seed one.txt");
    };
    // The host's answers, from an identical directory.
    let host_scratch = tempfile::tempdir().expect("host scratch");
    let host_dir = host_scratch.path().join("crt");
    seed(&host_dir);
    let host = host_probe_report(&["crt".as_ref(), "HOST".as_ref(), host_dir.as_os_str()]);
    let mut violations: Vec<String> = Vec::new();
    if host.get("HOST_MSVCRT_LOADED_AT_START").map(String::as_str) != Some("yes") {
        violations.push(format!(
            "(host) msvcrt.dll was not loaded at start: {:?}",
            host.get("HOST_MSVCRT_LOADED_AT_START")
        ));
    }
    // The host's own handles all name one file (a check of the probe).
    let identity_keys = |key: &str| -> Vec<String> {
        CRT_RUNTIMES
            .iter()
            .flat_map(|crt| {
                CRT_OPEN_ENTRIES
                    .iter()
                    .map(move |entry| format!("{key}_{crt}_{entry}_READ_INFO"))
            })
            .collect()
    };
    let host_win32 = host.get("HOST_WIN32_INFO").cloned().unwrap_or_default();
    for name in identity_keys("HOST") {
        let got = host.get(&name).map(String::as_str).unwrap_or("<missing>");
        if !got.starts_with("OK:") || got != host_win32 {
            violations.push(format!(
                "(host) {name}={got}, the CreateFileW handle's {host_win32}"
            ));
        }
    }
    // Every other key is compared with the sandbox's, by name.
    let compared: Vec<(&String, &String)> = host
        .iter()
        .filter(|(k, _)| k.as_str() != "HOST_WIN32_INFO" && !k.ends_with("_READ_INFO"))
        .collect();
    if compared.len() < 100 {
        violations.push(format!(
            "(host) the probe reported only {} comparable keys",
            compared.len()
        ));
    }

    let mut contexts: Vec<String> = Vec::new();
    let mut known_gaps: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let dir = workspace.path().join("crt");
        seed(&dir);
        let script = format!(
            "{} crt WS {}; echo CRT_PROBE_DONE",
            bash_single_quote(&path_for_bash(&probe)),
            bash_single_quote(&dir.to_string_lossy()),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("CRT_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        // The session's files are the branch's.
        let mut on_host: Vec<String> = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        on_host.sort();
        if on_host != ["one.txt", "sub"] {
            violations.push(format!(
                "({label}) the host workspace's crt directory holds {on_host:?} after the session"
            ));
        }
        // The file's identity on the host, after the session: an unmodified
        // workspace file reports its host file's (§ 5.8 "File identity").
        let one = dir.join("one.txt");
        let host_one = host_probe_report(&[
            "identity".as_ref(),
            "HOSTWS".as_ref(),
            format!("ONE={}", one.display()).as_ref(),
        ]);
        let host_index = host_one.get("HOSTWS_ONE_INFO").cloned().unwrap_or_default();
        let win32 = sandboxed.get("WS_WIN32_INFO").cloned().unwrap_or_default();
        let mut lines = vec![format!(
            "  WS_WIN32_INFO: sandbox={win32} host file={host_index}"
        )];
        if !win32.starts_with("OK:") || win32 != host_index {
            violations.push(format!(
                "({label}) WS_WIN32_INFO={win32}: the host file's identity is {host_index}"
            ));
        }
        for name in identity_keys("WS") {
            let got = sandboxed.get(&name).map(String::as_str).unwrap_or("<missing>");
            lines.push(format!("  {name}: sandbox={got}"));
            if got != host_index {
                violations.push(format!(
                    "({label}) {name}={got}: the CreateFileW handle reports {win32}, the host file is {host_index}"
                ));
            }
        }
        for (host_key, want) in &compared {
            let name = format!("WS{}", host_key.trim_start_matches("HOST"));
            let got = sandboxed.get(&name).map(String::as_str).unwrap_or("<missing>");
            lines.push(format!("  {name}: host={want} sandbox={got}"));
            let known = crt_known_gap(host_key.trim_start_matches("HOST_"));
            match (got == want.as_str(), known) {
                (true, None) => {}
                (false, None) => violations.push(format!(
                    "({label}) {name}: the sandbox reports `{got}`, the host `{want}`"
                )),
                (false, Some(issue)) => known_gaps.push(format!(
                    "({label}) {name}: the sandbox reports `{got}`, the host `{want}` ({issue})"
                )),
                (true, Some(issue)) => violations.push(format!(
                    "({label}) {name} now matches the host (`{want}`): remove it from \
                     `crt_known_gap` and close {issue}"
                )),
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!(
        "[{TEST}] {} known gap(s), each an open issue:\n{}",
        known_gaps.len(),
        known_gaps.join("\n")
    ));
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The issue (this repository's `issues/`, or agent-harbor-pm's) that
/// records why the `drive_alias_probe crt` cell `rest`
/// (`<CRT>_<ENTRY>_<CASE>`) differs from the host, for the cells a defect
/// outside the C runtime path is known to change. Every such cell is
/// measured and listed;
/// [`e2e_windows_sandbox_a_crt_open_is_the_open_it_makes_on_the_host`]
/// counts it as a violation once it matches the host again, so the fix that
/// closes the issue removes its rule here.
fn crt_known_gap(rest: &str) -> Option<&'static str> {
    // Every cell matches the host since the rename (aab5cb9cc), the query by
    // name (7a9c6706c) and the listing-metadata fixes; a new gap adds its
    // rule here, naming its issue.
    let _ = rest;
    None
}

/// **A `CreateFile2` open of a workspace object does everything its extended
/// parameters ask, as the same `CreateFileW` open does on the host**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, "File attributes").
///
/// `CreateFile2` takes in `CREATEFILE2_EXTENDED_PARAMETERS` what
/// `CreateFileW` takes as arguments: the attributes of a new file
/// (`dwFileAttributes`), the `FILE_FLAG_*` bits (`dwFileFlags`), the
/// quality-of-service bits, the security attributes (inheritance) and a
/// template file. On the interpose transport (§ 5.8 map on) and the WinFsp
/// transport, `drive_alias_probe create2` opens workspace objects through
/// `CreateFileW` and through `CreateFile2` alike: new files created read-only,
/// hidden and system, temporary and not content-indexed; a hidden file
/// replaced without naming it hidden (refused) and naming it; an overwrite
/// merging its attributes; delete-on-close; a directory without and with
/// backup semantics; an inheritable handle; a new file from a hidden,
/// read-only template; and `CreateFile2` with a `dwSize` too small. Required:
/// every answer — whether the open succeeds, its last-error value or error
/// code, the attributes the object is left with — is the host's from an
/// identical directory, and nothing the session creates reaches the host
/// workspace.
///
/// Until this test's commit the `CreateFile2` hook passed the daemon only
/// `dwFileFlags`, so a `CreateFile2` named no attributes, and it accepted a
/// `dwSize` smaller than the structure; and a new file created naming
/// `FILE_ATTRIBUTE_NOT_CONTENT_INDEXED` got it through either API, which
/// NTFS does not give at creation — 12 cells per transport
/// (issue `2026-10-07-a-workspace-file-created-through-createfile2-loses-its-attributes`, fixed in `a484de5629`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_createfile2_open_does_what_its_parameters_ask() {
    const TEST: &str = "a_createfile2_open_does_what_its_parameters_ask";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    // The host's answers, from an identical (empty) directory.
    let host_scratch = tempfile::tempdir().expect("host scratch");
    let host_dir = host_scratch.path().join("cf2");
    std::fs::create_dir_all(&host_dir).expect("create2 fixture dir");
    let host = host_probe_report(&["create2".as_ref(), "HOST".as_ref(), host_dir.as_os_str()]);
    let mut violations: Vec<String> = Vec::new();
    // The probe's own check: on the host, `CreateFile2` answers what
    // `CreateFileW` answers for every case both make.
    for (name, want) in host.iter().filter(|(k, _)| k.starts_with("HOST_W_")) {
        let f2 = name.replacen("HOST_W_", "HOST_F2_", 1);
        if host.get(&f2) != Some(want) {
            violations.push(format!(
                "(host) {f2}={:?}, where {name}={want}",
                host.get(&f2)
            ));
        }
    }
    if host.len() < 50 {
        violations.push(format!(
            "(host) the probe reported only {} keys",
            host.len()
        ));
    }

    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let dir = workspace.path().join("cf2");
        std::fs::create_dir_all(&dir).expect("create2 fixture dir");
        let script = format!(
            "{} create2 WS {}; echo CREATE2_PROBE_DONE",
            bash_single_quote(&path_for_bash(&probe)),
            bash_single_quote(&dir.to_string_lossy()),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("CREATE2_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        let on_host: Vec<String> = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        if !on_host.is_empty() {
            violations.push(format!(
                "({label}) the host workspace's cf2 directory holds {on_host:?} after the session"
            ));
        }
        let mut lines = Vec::new();
        for (host_key, want) in &host {
            let name = format!("WS{}", host_key.trim_start_matches("HOST"));
            let got = sandboxed.get(&name).map(String::as_str).unwrap_or("<missing>");
            lines.push(format!("  {name}: host={want} sandbox={got}"));
            if got != want.as_str() {
                violations.push(format!(
                    "({label}) {name}: the sandbox reports `{got}`, the host `{want}`"
                ));
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// One object [`e2e_windows_sandbox_files_report_and_keep_their_attributes`]
/// looks at: its probe label and name, whether it is a directory, the
/// attributes the fixture gives it (beyond `FILE_ATTRIBUTE_ARCHIVE`, which a
/// written file has), the attributes the sandbox then sets on it and how
/// (`drive_alias_probe setattrs`), and whether the operations its
/// attributes decide are tried on it (`drive_alias_probe semantics`).
struct AttrCase {
    label: &'static str,
    name: &'static str,
    dir: bool,
    initial: u32,
    set: Option<(&'static str, u32)>,
    semantics: bool,
}

const ATTR_READONLY: u32 = 0x1;
const ATTR_SYSTEM: u32 = 0x4;
const ATTR_DIRECTORY: u32 = 0x10;

/// The attribute bits a program reads and sets, and the operations they
/// decide: read-only (a write open and a delete are refused), hidden and
/// system, not-content-indexed, a hidden directory, a read-only directory
/// (which NTFS does not hold read-only); set through
/// `SetFileAttributesW` and through `FILE_BASIC_INFO`, and cleared.
const ATTR_CASES: [AttrCase; 10] = [
    AttrCase {
        label: "PLAIN",
        name: "plain.txt",
        dir: false,
        initial: 0,
        set: None,
        semantics: false,
    },
    AttrCase {
        label: "RDONLY",
        name: "readonly.txt",
        dir: false,
        initial: ATTR_READONLY,
        set: None,
        semantics: true,
    },
    AttrCase {
        label: "HIDDEN",
        name: "hidden.txt",
        dir: false,
        initial: ATTR_HIDDEN,
        set: None,
        semantics: false,
    },
    AttrCase {
        label: "SYSTEM",
        name: "system.txt",
        dir: false,
        initial: ATTR_SYSTEM,
        set: None,
        semantics: false,
    },
    AttrCase {
        label: "NCI",
        name: "nci.txt",
        dir: false,
        initial: ATTR_NOT_CONTENT_INDEXED,
        set: None,
        semantics: false,
    },
    AttrCase {
        label: "HDIR",
        name: "hdir",
        dir: true,
        initial: ATTR_HIDDEN,
        set: None,
        semantics: false,
    },
    AttrCase {
        label: "RODIR",
        name: "rodir",
        dir: true,
        initial: ATTR_READONLY,
        set: None,
        semantics: true,
    },
    AttrCase {
        label: "SETAPI",
        name: "set-api.txt",
        dir: false,
        initial: 0,
        set: Some(("API", ATTR_HIDDEN | ATTR_READONLY | ATTR_ARCHIVE)),
        semantics: true,
    },
    AttrCase {
        label: "SETBASIC",
        name: "set-basic.txt",
        dir: false,
        initial: 0,
        set: Some(("BASIC", ATTR_NOT_CONTENT_INDEXED | ATTR_SYSTEM)),
        semantics: false,
    },
    AttrCase {
        label: "CLEAR",
        name: "clear.txt",
        dir: false,
        initial: ATTR_READONLY | ATTR_HIDDEN,
        set: Some(("API", ATTR_NORMAL)),
        semantics: true,
    },
];

/// Populate `dir` with every [`ATTR_CASES`] object, each file holding
/// [`REPLACE_OLD`], with its initial attributes.
fn attr_fixture_dir(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).expect("attribute fixture dir");
    for case in &ATTR_CASES {
        let path = dir.join(case.name);
        let attributes = if case.dir {
            std::fs::create_dir(&path).expect("seed directory");
            case.initial
        } else {
            std::fs::write(&path, REPLACE_OLD).expect("seed");
            case.initial | ATTR_ARCHIVE
        };
        if case.initial != 0 {
            set_host_attributes(&path, attributes);
        }
    }
}

/// `SetFileAttributesW` on the host, which must succeed.
fn set_host_attributes(path: &std::path::Path, attributes: u32) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), attributes) };
    assert_ne!(ok, 0, "SetFileAttributesW {}", path.display());
}

/// Clear the attributes that keep a fixture from being removed (read-only),
/// so the temporary directory it lives in can be deleted.
fn clear_attr_fixture(dir: &std::path::Path) {
    for case in &ATTR_CASES {
        let path = dir.join(case.name);
        if host_attributes(&path).is_some() {
            set_host_attributes(&path, if case.dir { 0 } else { ATTR_NORMAL });
        }
    }
}

/// The `drive_alias_probe` invocations that make up one pass of
/// [`e2e_windows_sandbox_files_report_and_keep_their_attributes`] over the
/// objects of `dir`, keyed `<key>_<label>_…`, each the argument list of one
/// process: every attribute read before anything opens the objects
/// (`_R1`), the sets (`_SET`), every read again (`_R2`), then the
/// operations the attributes decide (`_SEM`).
fn attr_probe_commands(key: &str, dir: &std::path::Path) -> Vec<Vec<String>> {
    let item = |case: &AttrCase| {
        format!(
            "{key}_{}={}",
            case.label,
            dir.join(case.name).to_string_lossy()
        )
    };
    let reads = |step: &str| {
        std::iter::once("attrs".to_string())
            .chain(std::iter::once(step.to_string()))
            .chain(ATTR_CASES.iter().map(item))
            .collect::<Vec<_>>()
    };
    let sets = std::iter::once("setattrs".to_string())
        .chain(ATTR_CASES.iter().filter_map(|case| {
            case.set.map(|(how, attributes)| {
                format!(
                    "{key}_{}={how}={attributes:x}={}",
                    case.label,
                    dir.join(case.name).to_string_lossy()
                )
            })
        }))
        .collect();
    let semantics = std::iter::once("semantics".to_string())
        .chain(ATTR_CASES.iter().filter(|case| case.semantics).map(item))
        .collect();
    vec![reads("R1"), sets, reads("R2"), semantics]
}

/// What a class that may not change anything (a read-only directory) must
/// answer where the host answered `want` for the probe key `rest`
/// (`<label>_<step>_<what>`): every change is denied, so a set, a write
/// open and a delete fail `ERROR_ACCESS_DENIED`, the object is still there,
/// and a read after the set is the read before it.
fn unchanged_class_answer<'a>(
    host: &'a std::collections::BTreeMap<String, String>,
    rest: &str,
    want: &'a str,
) -> &'a str {
    if rest.ends_with("_SET")
        || rest.ends_with("_OPENW")
        || rest.ends_with("_DELETE")
        || rest.ends_with("_DISPOSE")
        || rest.ends_with("_ADD")
    {
        return "ERR:5";
    }
    if rest.ends_with("_GONE") {
        return "no";
    }
    if rest.contains("_R2_") {
        if let Some(first) = host.get(&format!("HOST_{}", rest.replace("_R2_", "_R1_"))) {
            return first;
        }
    }
    want
}

/// **Sandboxed files report and keep their own attributes, as on the host**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.2, § 5.8).
///
/// A program reads an object's `FILE_ATTRIBUTE_*` bits through its path
/// (`GetFileAttributesW` → `NtQueryAttributesFile`, `GetFileAttributesExW` →
/// `NtQueryFullAttributesFile`), through a listing of its directory
/// (`FindFirstFileW`, `NtQueryDirectoryFile`) and through a handle
/// (`GetFileInformationByHandle`, `FileBasicInfo`), and sets them through
/// `SetFileAttributesW` or `FILE_BASIC_INFO`; NTFS then refuses a write open
/// and a delete of a read-only file (and the replacement of a hidden or
/// system one without naming it,
/// [`e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host`]).
///
/// On the interpose transport (§ 5.8 map on) and the WinFsp transport, the
/// probe reads, sets and reads again every [`ATTR_CASES`] object, and tries a
/// write open and a delete of the read-only ones, in a workspace directory, a
/// `--mount-rw` carve-out and a read-only directory; the host does the same to
/// an identical directory. Required:
///
///  * workspace and carve-out: every answer is the host's — the attributes
///    each read reports before and after the set, the set's result, and what
///    a read-only file refuses;
///  * read-only directory: the reads are the host's, every set is denied
///    (`ERROR_ACCESS_DENIED`) and so are the write opens and deletes;
///  * on the host afterwards: the carve-out ends as the host's own directory
///    did; the workspace and the read-only directory are as the fixture left
///    them — what the session set on a workspace object is the branch's
///    (§ 5.2).
///
/// Measured before the fix: see
/// issue `2026-10-05-sandboxed-files-report-synthetic-attributes`, fixed in `9c0e2bd2d1`,
/// closed by this test's commit.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_files_report_and_keep_their_attributes() {
    const TEST: &str = "files_report_and_keep_their_attributes";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );

    // The host's answers, from an identical directory.
    let host_scratch = tempfile::tempdir().expect("host scratch");
    let host_dir = host_scratch.path().join("at");
    attr_fixture_dir(&host_dir);
    let mut host = std::collections::BTreeMap::new();
    for command in attr_probe_commands("HOST", &host_dir) {
        let args: Vec<&std::ffi::OsStr> = command.iter().map(std::ffi::OsStr::new).collect();
        host.extend(host_probe_report(&args));
    }
    let host_final: std::collections::BTreeMap<&str, Option<u32>> = ATTR_CASES
        .iter()
        .map(|case| (case.name, host_attributes(&host_dir.join(case.name))))
        .collect();
    clear_attr_fixture(&host_dir);

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let carveout = tempfile::tempdir().expect("carve-out");
        let readonly = tempfile::tempdir().expect("read-only dir");
        // (key, directory, may the session change it?)
        let dirs: [(&str, PathBuf, bool); 3] = [
            ("WS", workspace.path().join("at"), true),
            ("CARVE", carveout.path().join("at"), true),
            ("RO", readonly.path().join("at"), false),
        ];
        for (_, dir, _) in &dirs {
            attr_fixture_dir(dir);
        }
        let mut script = format!(
            "P={probe}; ",
            probe = bash_single_quote(&path_for_bash(&probe))
        );
        for (key, dir, _) in &dirs {
            for command in attr_probe_commands(key, dir) {
                script.push_str("\"$P\"");
                for arg in command {
                    script.push(' ');
                    script.push_str(&bash_single_quote(&arg));
                }
                script.push_str("; ");
            }
        }
        script.push_str("echo ATTR_PROBE_DONE");

        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(carveout.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("ATTR_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        let got = |name: &str| sandboxed.get(name).map(String::as_str).unwrap_or("<missing>");
        let mut lines = Vec::new();
        for (key, dir, may_change) in &dirs {
            // Every answer the host gave, under this class's key.
            for (host_key, want) in &host {
                let Some(rest) = host_key.strip_prefix("HOST_") else {
                    continue;
                };
                let name = format!("{key}_{rest}");
                let sandbox = got(&name);
                lines.push(format!("  {name}: host={want} sandbox={sandbox}"));
                let expected = if *may_change {
                    want.as_str()
                } else {
                    unchanged_class_answer(&host, rest, want)
                };
                if sandbox != expected {
                    violations.push(format!(
                        "({label}) {name}: the sandbox reports `{sandbox}`, expected \
                         `{expected}` (host `{want}`)"
                    ));
                }
            }
            // What is left on the host.
            for case in &ATTR_CASES {
                let left = host_attributes(&dir.join(case.name));
                let want = if *key == "CARVE" {
                    host_final[case.name]
                } else if case.dir {
                    Some(case.initial | ATTR_DIRECTORY)
                } else {
                    Some(case.initial | ATTR_ARCHIVE)
                };
                if left != want {
                    violations.push(format!(
                        "({label}) {key} {}: the host object has attributes {left:x?}, \
                         expected {want:x?}",
                        case.name
                    ));
                }
            }
        }
        for (_, dir, _) in &dirs {
            clear_attr_fixture(dir);
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// `drive_alias_probe open`'s arguments for the overlay-backed cache matrix of
/// [`e2e_windows_sandbox_an_overlay_cache_open_behaves_as_on_the_host`] in
/// `dir`: every [`OPEN_DISPOSITIONS`] disposition in every [`OPEN_STATES`]
/// state, keyed `<key>_<how>_<state>`, each followed by a read of what the
/// file holds after the open (`…_DATA`). A `BRANCH` file is written just
/// before it is opened.
fn overlay_cache_open_matrix(key: &str, dir: &str) -> Vec<String> {
    let mut args = vec!["open".to_string()];
    for how in OPEN_DISPOSITIONS {
        for state in OPEN_STATES {
            let path = format!(r"{dir}\{}", open_case_file(how, state));
            if state == "BRANCH" {
                args.extend([format!("{key}_SEED"), path.clone(), "WRITE".to_string()]);
            }
            args.extend([
                format!("{key}_{how}_{state}"),
                path.clone(),
                how.to_string(),
            ]);
            args.extend([
                format!("{key}_{how}_{state}_DATA"),
                path,
                "READ".to_string(),
            ]);
        }
    }
    args
}

/// **An open of an overlay-backed cache file behaves as on the host, and
/// leaves the host's file as it was** (`Local-Sandboxing-on-Windows.md`
/// § 1.2 transparency and isolation, § 5.2 row 2 "Overlay-backed cache":
/// "Read existing host data at same path; writes copy-up into session
/// upper; discarded at teardown").
///
/// A package-manager cache passed with `--overlay` is read from the host and
/// written in the session. On the interpose transport (§ 5.8 map on) and the
/// WinFsp transport, the probe opens a file of the cache for reading and
/// writing with every [`OPEN_DISPOSITIONS`] disposition in every
/// [`OPEN_STATES`] state — one of the host cache (`HOST`), one the program
/// wrote (`BRANCH`) and a missing one (`NONE`) — and reads what the file
/// holds afterwards; the host does the same in an identical directory.
/// Required: each open reports what the host's reports (success with the
/// same last-error value or `Information`, or failure with the same code),
/// the file then holds what it holds on the host — an open that does not
/// truncate keeps the host cache's content, one that does empties it, and
/// an exclusive create of an existing file collides — and after the session
/// the host cache holds exactly what it held before.
///
/// Measured before the fix (`origin/agents` ec3e088bb, both transports alike,
/// 29 violations each): a write-capable open of a file only the host cache
/// has was served on an EMPTY session copy reported as created
/// (`OPEN_ALWAYS`, `FILE_OPEN_IF`) or failed with an I/O error
/// (`OPEN_EXISTING`, `TRUNCATE_EXISTING`, `FILE_OPEN`, `FILE_OVERWRITE`; 1359
/// / `0xc00000e5`), and a missing file was an I/O error rather than not found
/// (issue `2026-10-06-a-write-open-of-an-overlay-cache-file-loses-its-host-content`, fixed in `5ccc30eed1`);
/// an exclusive create (`CREATE_NEW`, `FILE_CREATE`) of a missing file failed
/// and of one the session had written succeeded instead of colliding
/// (issue `2026-10-06-an-exclusive-create-in-an-overlay-cache-is-opened-as-open-existing`, fixed in `5ccc30eed1`).
/// Both issues are closed by this test's commit.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_an_overlay_cache_open_behaves_as_on_the_host() {
    const TEST: &str = "an_overlay_cache_open_behaves_as_on_the_host";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let seed = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir).expect("open fixture dir");
        for how in OPEN_DISPOSITIONS {
            std::fs::write(dir.join(open_case_file(how, "HOST")), "HOST").expect("seed");
        }
    };
    // What the host cache holds: the name and content of every file.
    let snapshot = |dir: &std::path::Path| -> std::collections::BTreeMap<String, String> {
        std::fs::read_dir(dir)
            .expect("list the overlay cache")
            .map(|entry| {
                let entry = entry.expect("overlay cache entry");
                let content = std::fs::read_to_string(entry.path()).unwrap_or_default();
                (entry.file_name().to_string_lossy().into_owned(), content)
            })
            .collect()
    };

    // The host's answers, from an identical directory.
    let host_scratch = tempfile::tempdir().expect("host scratch");
    let host_dir = host_scratch.path().join("op");
    seed(&host_dir);
    let host_args = overlay_cache_open_matrix("HOST", &host_dir.to_string_lossy());
    let host_args: Vec<&std::ffi::OsStr> = host_args.iter().map(AsRef::as_ref).collect();
    let host = host_probe_report(&host_args);

    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let cache = tempfile::tempdir().expect("overlay cache");
        let dir = cache.path().join("op");
        seed(&dir);
        let before = snapshot(&dir);

        let mut script = format!(
            "P={}; D={}; \"$P\"",
            bash_single_quote(&path_for_bash(&probe)),
            bash_single_quote(&dir.to_string_lossy())
        );
        for arg in overlay_cache_open_matrix("OVL", "$D") {
            script.push_str(&format!(" \"{arg}\""));
        }
        script.push_str("; echo OPEN_PROBE_DONE");

        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--overlay")
            .arg(cache.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("OPEN_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        let mut lines = Vec::new();
        for how in OPEN_DISPOSITIONS {
            for state in OPEN_STATES {
                for suffix in ["", "_DATA"] {
                    let want = host
                        .get(&format!("HOST_{how}_{state}{suffix}"))
                        .map(String::as_str)
                        .unwrap_or("<missing>");
                    let name = format!("OVL_{how}_{state}{suffix}");
                    let got = sandboxed.get(&name).map(String::as_str).unwrap_or("<missing>");
                    lines.push(format!("  {name}: host={want} sandbox={got}"));
                    if got != want {
                        violations.push(format!(
                            "({label}) {name}: the sandbox reports `{got}`, the host `{want}`"
                        ));
                    }
                }
            }
        }
        // Isolation: whatever the session did, the host cache is as it was.
        let after = snapshot(&dir);
        if after != before {
            violations.push(format!(
                "({label}) the session changed the host cache: before {before:?}, after {after:?}"
            ));
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The fields of a `drive_alias_probe by-name` result (`OK:<name>=<hex>,…`,
/// with `/<IoStatusBlock.Information>` after an `NtQueryInformationByName`
/// one), or `None` for a failure.
fn by_name_fields(value: &str) -> Option<std::collections::BTreeMap<String, String>> {
    let body = value.strip_prefix("OK:")?;
    let body = body.rsplit_once('/').map_or(body, |(fields, _)| fields);
    Some(
        body.split(',')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

/// The 128-bit `FileId128` a workspace object reports for the 64-bit file
/// index `id` (hex, as the probe prints it): the index zero-extended
/// (§ 5.8 "File identity"), printed as the probe prints it (high half
/// first).
fn zero_extended_id128(id: &str) -> Option<String> {
    let index = u64::from_str_radix(id, 16).ok()?;
    Some(format!("{:016x}{index:016x}", 0))
}

/// A `python.exe` of version 3.12 or later — the first CPython whose
/// `os.stat` asks `GetFileInformationByName` — from `AH_TEST_PYTHON` or
/// `PATH`, or `None`.
fn python_312_or_later() -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let candidate = std::env::var_os("AH_TEST_PYTHON")
        .map(PathBuf::from)
        .or_else(|| which::which("python").ok())?;
    let output = Command::new(&candidate)
        .args(["-I", "-c", "import sys; print(sys.version_info >= (3, 12))"])
        .reliable_output()
        .ok()?;
    (String::from_utf8_lossy(&output.stdout).trim() == "True").then_some(candidate)
}

/// What the probe's Python program prints for each `<label>=<path>`:
/// `PY_<label>_STAT` / `_LSTAT` (`os.stat` / `os.lstat`: size, file id,
/// volume serial, links, attributes, reparse tag, write time, creation
/// time — or the Windows error), `_EXISTS` (`os.path.exists`) and, for a
/// file, `_FSTAT` (`os.fstat` of an open of it: the id and serial it
/// reports, which `os.path.samefile` compares). Every stat comes before any
/// open: in the sandbox an open copies the object up.
const BY_NAME_PYTHON: &str = r#"import os, sys
items = [a.split("=", 1) for a in sys.argv[1:]]
def show(s):
    return "size=%d,ino=%x,dev=%x,nlink=%d,attrs=%x,tag=%x,mtime=%d,birth=%d" % (
        s.st_size, s.st_ino, s.st_dev, s.st_nlink, s.st_file_attributes,
        s.st_reparse_tag, s.st_mtime_ns, getattr(s, "st_birthtime_ns", 0))
for label, path in items:
    for name, fn in (("STAT", os.stat), ("LSTAT", os.lstat)):
        try:
            print("PY_%s_%s=OK:%s" % (label, name, show(fn(path))))
        except OSError as e:
            print("PY_%s_%s=ERR:%s" % (label, name, e.winerror))
    print("PY_%s_EXISTS=%s" % (label, os.path.exists(path)))
for label, path in items:
    if os.path.isfile(path):
        with open(path, "rb") as f:
            s = os.fstat(f.fileno())
            print("PY_%s_FSTAT=OK:ino=%x,dev=%x" % (label, s.st_ino, s.st_dev))
print("PY_DONE=OK")
"#;

/// The probe's by-name labels whose object the session leaves as the host
/// has it, and where it is (relative to the workspace fixture directory,
/// or `CARVE:` / `RO:` for the carve-out and the read-only directory).
const BY_NAME_UNCHANGED: [(&str, &str); 9] = [
    ("FILE", "host.txt"),
    ("DIR", "sub"),
    ("HL", "hl-a.txt"),
    ("J", "linked"),
    ("RO", "ro.txt"),
    ("CF", "CARVE:c.txt"),
    ("CD", "CARVE:cd"),
    ("RF", "RO:r.txt"),
    ("RD", "RO:rd"),
];

/// The [`BY_NAME_UNCHANGED`] labels of host objects the session passes
/// through — in the carve-out and in the read-only directory — which every
/// open reaches through the § 5.8 map on the AgentHarborFS volume.
const BY_NAME_PASSTHROUGH: [&str; 4] = ["CF", "CD", "RF", "RD"];

/// What the probe asks of a handle on each object, beyond a query by name:
/// the stat classes (`H_<class>`), `FileStatLxInformation` on a handle that
/// may read it (`HX_STATLX`), and the identity classes `FileIdInformation`
/// (`H_ID`) and `FileInternalInformation` (`H_INTERNAL`).
const BY_NAME_HANDLE_KEYS: [&str; 7] = [
    "H_STAT",
    "H_STATLX",
    "H_CASE",
    "H_BASIC",
    "HX_STATLX",
    "H_ID",
    "H_INTERNAL",
];

/// The classes the probe reports for each label, and the checks a query
/// makes of its arguments.
const BY_NAME_CLASS_KEYS: [&str; 4] = ["STAT", "STATLX", "CASE", "BASIC"];

/// The objects whose name the probe takes while it holds handles on them
/// (`drive_alias_probe by-name`'s `nameless-<how>:` items): label, how the
/// name goes — `pending` (a delete disposition set through another open),
/// `posix` (a delete with POSIX semantics through another open, which takes
/// the name), `moved` (renamed on the host, outside the sandbox),
/// `replaced` (renamed on the host and another file made at the name) —
/// where it is (`CARVE:` / `RO:` / the workspace fixture directory), and
/// whether it is a directory.
const BY_NAME_NAMELESS: [(&str, &str, &str, bool); 14] = [
    ("CFP", "pending", "CARVE:cfp.txt", false),
    ("CFX", "posix", "CARVE:cfx.txt", false),
    ("CFM", "moved", "CARVE:cfm.txt", false),
    ("CFR", "replaced", "CARVE:cfr.txt", false),
    ("CDP", "pending", "CARVE:cdp", true),
    ("CDX", "posix", "CARVE:cdx", true),
    ("CDM", "moved", "CARVE:cdm", true),
    ("RFM", "moved", "RO:rfm.txt", false),
    ("RFR", "replaced", "RO:rfr.txt", false),
    ("RDM", "moved", "RO:rdm", true),
    ("WFP", "pending", "wfp.txt", false),
    ("WFX", "posix", "wfx.txt", false),
    ("WDP", "pending", "wdp", true),
    ("WDX", "posix", "wdx", true),
];

/// Make each [`BY_NAME_NAMELESS`] object where `where_is` puts it, and the
/// signal directory `sig`; the probe's items for them.
fn seed_nameless(where_is: &dyn Fn(&str) -> PathBuf, sig: &std::path::Path) -> Vec<String> {
    std::fs::create_dir_all(sig).expect("signal dir");
    let mut items: Vec<String> = BY_NAME_NAMELESS
        .iter()
        .map(|(label, how, rel, is_dir)| {
            let path = where_is(rel);
            if *is_dir {
                std::fs::create_dir(&path).expect("nameless dir");
            } else {
                std::fs::write(&path, label.as_bytes()).expect("nameless file");
            }
            let how = if *how == "replaced" { "moved" } else { how };
            format!("{label}=nameless-{how}:{}", path.display())
        })
        .collect();
    items.push(format!("SIG=signal:{}", sig.display()));
    items
}

/// Rename the `moved` and `replaced` [`BY_NAME_NAMELESS`] objects on the
/// host — outside any sandbox — once the probe holds its handles on them
/// (`<sig>\READY`), make another file at each `replaced` one's name, and let
/// the probe go on (`<sig>\GO`). Gives up when `done` is set first (the
/// probe never got that far; it reports `NL_MOVED`).
fn move_nameless_on_the_host(
    where_is: impl Fn(&str) -> PathBuf + Send + 'static,
    sig: PathBuf,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !sig.join("READY").exists() {
            if done.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        for (_, how, rel, _) in BY_NAME_NAMELESS {
            if !matches!(how, "moved" | "replaced") {
                continue;
            }
            let path = where_is(rel);
            let mut moved = path.clone().into_os_string();
            moved.push(".moved");
            std::fs::rename(&path, &moved).expect("rename on the host");
            if how == "replaced" {
                std::fs::write(&path, b"ANOTHER OBJECT AT THE NAME").expect("replace");
            }
        }
        std::fs::write(sig.join("GO"), b"GO").expect("GO");
    })
}

/// What the probe reports of a nameless handle that must be compared with
/// the host: the stat classes, `FileStatLxInformation` with `FILE_READ_EA`,
/// `FileIdInformation`, `FileInternalInformation`, and `FileStatLxInformation`
/// without `FILE_READ_EA` but on a workspace object, whose forwarded handle
/// carries more access than the program asked (agent-harbor-pm
/// `issues/2026-10-13-a-workspace-handle-answers-what-its-granted-access-does-not-allow.md`).
fn nameless_handle_keys(label: &str) -> Vec<&'static str> {
    BY_NAME_HANDLE_KEYS
        .iter()
        .copied()
        .filter(|key| !(label.starts_with('W') && *key == "H_STATLX"))
        .collect()
}

/// How a nameless handle's answer `post` differs from the same handle's
/// answer `pre`, before its object lost its name, against what the host's
/// does (`host_pre` → `host_post`, on an object of its own made the same
/// way): `None` when they agree — the same status; for an answer, the same
/// fields changed, and a changed `links` to the host's value. The access
/// and change times are not compared: the rename made on the host moves
/// them, and the host's object is another object.
fn nameless_difference(host_pre: &str, host_post: &str, pre: &str, post: &str) -> Option<String> {
    let status = |v: &str| {
        if v.starts_with("OK:") {
            "OK".to_string()
        } else {
            v.to_string()
        }
    };
    if status(host_post) != status(post) {
        return Some(format!("`{post}`, the host `{host_post}`"));
    }
    let (Some(hp), Some(hq)) = (by_name_fields(host_pre), by_name_fields(host_post)) else {
        return None;
    };
    let (Some(sp), Some(sq)) = (by_name_fields(pre), by_name_fields(post)) else {
        return Some(format!("before `{pre}`, after `{post}`"));
    };
    let changed = |a: &std::collections::BTreeMap<String, String>,
                   b: &std::collections::BTreeMap<String, String>| {
        a.keys()
            .filter(|k| !matches!(k.as_str(), "atime" | "chtime") && a.get(*k) != b.get(*k))
            .cloned()
            .collect::<Vec<_>>()
    };
    let (host_changed, changed_here) = (changed(&hp, &hq), changed(&sp, &sq));
    if host_changed != changed_here
        || (host_changed.contains(&"links".to_string()) && hq.get("links") != sq.get("links"))
    {
        return Some(format!(
            "`{pre}` -> `{post}` changed {changed_here:?}; the host's {host_changed:?} (links {:?})",
            hq.get("links")
        ));
    }
    None
}

/// **A query of an object by name reports what the host reports for it**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, "A query by
/// name"; § 5.8 "File identity").
///
/// `GetFileInformationByName` (Windows 11 24H2+) is `NtQueryInformationByName`,
/// and CPython ≥ 3.12's `os.stat` / `os.lstat` ask it first. On the
/// interpose transport (§ 5.8 map on) and the WinFsp transport a sandboxed
/// `drive_alias_probe by-name` queries, through both entry points and in
/// every class they take (`FileStat`, `FileStatLx`, `FileCaseSensitive`,
/// `FileStatBasic`), with a buffer too short and with a class the call does
/// not take:
///
///  * workspace objects the session has not changed — a file, a directory,
///    a hard-link name, a junction made on the host, a read-only file — and
///    a file and a directory in a writable carve-out and in a read-only
///    directory: every answer must be the host's, field for field (a
///    workspace object's `FileId128` is its index zero-extended, § 5.8);
///  * a handle on each of those carve-out and read-only-directory objects:
///    the stat classes, `FileStatLxInformation` on a handle opened with and
///    without `FILE_READ_EA`, `FileIdInformation` and
///    `FileInternalInformation` must answer as the host's handle does;
///  * a handle whose object loses its name while the handle is held — a
///    delete pending on it, a delete with POSIX semantics, a rename on the
///    host outside the sandbox, the same with another file made at the name
///    ([`BY_NAME_NAMELESS`]: carve-out files and directories, read-only
///    files and directories, workspace files and directories): every class
///    answers as the host's handle on an object of its own made the same way
///    does — the same status, the same fields changed (`NumberOfLinks` 0
///    after a delete), the rest still the object's ([`nameless_difference`]);
///  * a name that is not there, a name below a missing directory and a file
///    the session deleted: the host's "not found" answers, name and path
///    told apart; a file with a delete pending: the host's
///    `STATUS_DELETE_PENDING`;
///  * objects the session made or changed — a written file, a new file, a
///    new directory, a junction made in the branch: the answer by name must
///    be what a query of a handle of the object reports in the session (the
///    content's size, the object's identity, a directory's and a link's
///    attributes and tag), and no directory is case-sensitive.
///
/// Then a Python ≥ 3.12 program (when the machine has one) stats workspace
/// objects: an unchanged file's and directory's `os.stat` must be the
/// host's, a deleted file must not exist, a written and a created file must
/// exist with their new size, and `os.stat` and `os.fstat` of a file must
/// name the same file. The host workspace is unchanged afterwards.
///
/// Until this test's commit no hook answered the query: the kernel looked
/// a workspace path up on the AgentHarborFS volume, which answered
/// `STATUS_INVALID_PARAMETER` for every existing object, a carve-out's and
/// a read-only directory's included (CPython then falls back to opening
/// it), and "not found" for every object the session made, so `os.stat` of
/// a file the session created raised `FileNotFoundError`: 80 of the 130
/// by-name cells compared differed on each transport (agent-harbor-pm
/// `issues/2026-10-07-getfileinformationbyname-of-a-workspace-file-fails-not-found.md`,
/// closed by that commit).
///
/// Until the handle checks' commit a handle on a carve-out's or a read-only
/// directory's object — served by the AgentHarborFS volume behind the § 5.8
/// map, whose WinFsp driver implements none of these classes — failed
/// `FileStatInformation`, `FileStatBasicInformation`,
/// `FileCaseSensitiveInformation`, `FileStatLxInformation` (with
/// `FILE_READ_EA`) and `FileIdInformation` `STATUS_INVALID_PARAMETER` where
/// the host answers: 20 of the 28 handle cells per transport (agent-harbor-pm
/// `issues/2026-10-08-a-handle-on-a-carve-out-file-fails-the-stat-information-classes.md`,
/// closed by that commit).
///
/// Until the nameless checks' commit that answer was the query by name of
/// the handle's name, which a carve-out's or read-only object no longer has
/// once its delete is pending (the answer then held none of the object's
/// fields), a POSIX delete took it or the host renamed it
/// (`STATUS_INVALID_PARAMETER`), or which another object holds (its
/// answer): 52 of the 112 nameless cells per transport differed from the
/// host, on NTFS and ReFS (agent-harbor-pm
/// `issues/2026-10-13-a-handle-whose-carve-out-object-lost-its-name-fails-the-stat-classes.md`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_query_by_name_reports_what_the_host_does() {
    const TEST: &str = "a_query_by_name_reports_what_the_host_does";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let python = python_312_or_later();
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let cmd_exe = PathBuf::from(&system_root).join("System32").join("cmd.exe");
    let junction = |link: &std::path::Path, target: &std::path::Path| {
        let mut mklink = Command::new(&cmd_exe);
        mklink.args(["/c", "mklink", "/J"]).arg(link).arg(target);
        let output = bounded_command::output_bounded(mklink);
        assert!(
            link.exists(),
            "mklink /J failed: {} {}",
            output.stdout,
            output.stderr
        );
    };
    // The host's answers for a missing name, a missing path and a pending
    // delete, on objects of their own.
    let host_only = tempfile::tempdir().expect("host-only dir");
    std::fs::write(host_only.path().join("pend.txt"), b"PEND").expect("pend");
    let host_only_report = host_probe_report(&[
        "by-name".as_ref(),
        "HOST".as_ref(),
        format!("MISS={}", host_only.path().join("nope.txt").display()).as_ref(),
        format!("MISSP={}", host_only.path().join(r"nodir\x.txt").display()).as_ref(),
        format!("P=pending:{}", host_only.path().join("pend.txt").display()).as_ref(),
    ]);
    // The host's answers through handles whose objects lose their names, on
    // objects of its own made the same way.
    let host_nameless = tempfile::tempdir().expect("host nameless dir");
    let host_nameless_report = {
        let root = host_nameless.path().to_path_buf();
        let where_is = move |rel: &str| root.join(rel.rsplit(':').next().unwrap_or(rel));
        let sig = host_nameless.path().join("sig");
        let items = seed_nameless(&where_is, &sig);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mover = move_nameless_on_the_host(where_is, sig, done.clone());
        let mut args: Vec<&std::ffi::OsStr> = vec!["by-name".as_ref(), "HOST".as_ref()];
        args.extend(items.iter().map(|i| std::ffi::OsStr::new(i.as_str())));
        let report = host_probe_report(&args);
        done.store(true, std::sync::atomic::Ordering::Release);
        mover.join().expect("host mover");
        report
    };
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    if host_nameless_report.get("HOST_NL_MOVED").map(String::as_str) != Some("OK") {
        violations.push(format!(
            "(host) the nameless objects were not moved: {:?}",
            host_nameless_report.get("HOST_NL_MOVED")
        ));
    }
    if host_only_report.get("HOST_P_PENDING_SET").map(String::as_str) != Some("OK")
        || host_only_report.get("HOST_P_NT_STAT").map(String::as_str) != Some("ERR:0xc0000056")
    {
        violations.push(format!(
            "(host) a pending delete reads {:?} / {:?}: the host run should read STATUS_DELETE_PENDING",
            host_only_report.get("HOST_P_PENDING_SET"),
            host_only_report.get("HOST_P_NT_STAT")
        ));
    }
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let carveout = tempfile::tempdir().expect("carve-out");
        let readonly = tempfile::tempdir().expect("read-only dir");
        let ws = workspace.path().join("bn");
        std::fs::create_dir_all(ws.join("sub")).expect("sub");
        std::fs::create_dir_all(ws.join("pydir")).expect("pydir");
        // The junction the session makes points here, not at `sub`: making
        // it copies its target up, and `sub` is compared with the host as an
        // object the session has not changed.
        std::fs::create_dir_all(ws.join("bsub")).expect("bsub");
        for (name, content) in [
            ("host.txt", "HOST"),
            (r"sub\in.txt", "IN"),
            ("hl-a.txt", "HL"),
            ("ro.txt", "RO"),
            ("gone.txt", "GONE"),
            ("written.txt", "BEFORE"),
            ("pend.txt", "PEND"),
            ("py.txt", "PYTHON"),
            ("pygone.txt", "PYGONE"),
            ("pywritten.txt", "BEFORE"),
        ] {
            std::fs::write(ws.join(name), content).expect("seed");
        }
        std::fs::hard_link(ws.join("hl-a.txt"), ws.join("hl-b.txt")).expect("hard link");
        junction(&ws.join("linked"), &ws.join("sub"));
        set_host_attributes(&ws.join("ro.txt"), 0x21);
        std::fs::write(carveout.path().join("c.txt"), b"CARVE").expect("carve");
        std::fs::create_dir(carveout.path().join("cd")).expect("carve dir");
        std::fs::write(readonly.path().join("r.txt"), b"READONLY").expect("ro");
        std::fs::create_dir(readonly.path().join("rd")).expect("ro dir");
        let where_is = |rel: &str| -> PathBuf {
            if let Some(rest) = rel.strip_prefix("CARVE:") {
                carveout.path().join(rest)
            } else if let Some(rest) = rel.strip_prefix("RO:") {
                readonly.path().join(rest)
            } else {
                ws.join(rel)
            }
        };
        let unchanged: Vec<String> = BY_NAME_UNCHANGED
            .iter()
            .map(|(l, rel)| format!("{l}={}", where_is(rel).display()))
            .chain([format!("PYF={}", ws.join("py.txt").display())])
            .collect();
        // The host's answers, before the session (an open in the session
        // copies an object up, and the copy is read rather than the host's).
        let mut host_args: Vec<std::ffi::OsString> = vec!["by-name".into(), "HOST".into()];
        host_args.extend(unchanged.iter().map(Into::into));
        let host_refs: Vec<&std::ffi::OsStr> = host_args.iter().map(|a| a.as_os_str()).collect();
        let mut host = host_probe_report(&host_refs);
        host.extend(host_only_report.clone());
        let py_items = [
            format!("PYF={}", ws.join("py.txt").display()),
            format!("PYD={}", ws.join("pydir").display()),
            format!("PYGONE={}", ws.join("pygone.txt").display()),
            format!("PYW={}", ws.join("pywritten.txt").display()),
            format!("PYNEW={}", ws.join("pynew.txt").display()),
        ];
        if let Some(py) = &python {
            let output = bounded_command::output_bounded({
                let mut c = Command::new(py);
                c.args(["-I", "-c", BY_NAME_PYTHON]).args(&py_items[..2]);
                c
            });
            for (k, v) in drive_alias_results(&output.stdout) {
                host.insert(format!("H{k}"), v);
            }
        }
        if host.get("HOST_FILE_W_STAT").map(String::as_str) == Some("UNAVAILABLE") {
            skip(
                TEST,
                "this Windows has no GetFileInformationByName (24H2 or later)",
            );
            return;
        }

        let q = |p: &std::path::Path| bash_single_quote(&p.to_string_lossy());
        let mut session_items: Vec<String> = unchanged.clone();
        session_items.retain(|i| !i.starts_with("PYF="));
        session_items.extend([
            format!("MISS={}", ws.join("nope.txt").display()),
            format!("MISSP={}", ws.join(r"nodir\x.txt").display()),
            format!("GONE={}", ws.join("gone.txt").display()),
            format!("P=pending:{}", ws.join("pend.txt").display()),
            format!("WRITTEN={}", ws.join("written.txt").display()),
            format!("NEW={}", ws.join("new.txt").display()),
            format!("NEWDIR={}", ws.join("newdir").display()),
            format!("BLINK={}", ws.join("blink").display()),
        ]);
        let nameless_where = {
            let (carve, ro, ws) = (
                carveout.path().to_path_buf(),
                readonly.path().to_path_buf(),
                ws.clone(),
            );
            move |rel: &str| -> PathBuf {
                if let Some(rest) = rel.strip_prefix("CARVE:") {
                    carve.join(rest)
                } else if let Some(rest) = rel.strip_prefix("RO:") {
                    ro.join(rest)
                } else {
                    ws.join(rel)
                }
            }
        };
        let sig = carveout.path().join("sig");
        session_items.extend(seed_nameless(&nameless_where, &sig));
        let python_call = match &python {
            Some(py) => format!(
                "{} -I -c {} {}; ",
                bash_single_quote(&path_for_bash(py)),
                bash_single_quote(BY_NAME_PYTHON),
                py_items.iter().map(|i| bash_single_quote(i)).collect::<Vec<_>>().join(" ")
            ),
            None => String::new(),
        };
        // MSYS2 rewrites an argument starting with `/`, hence the exclusion.
        let script = format!(
            "P={probe}; \"$P\" delete W_GONE {gone}; \"$P\" delete W_PYGONE {pygone}; \
             \"$P\" write W_WRITTEN {written} WRITTEN-BY-SESSION; \
             \"$P\" write W_PYW {pyw} PY-WRITTEN; \"$P\" write W_NEW {new} NEW; \
             \"$P\" write W_PYNEW {pynew} PYNEW; \
             \"$P\" mkdir W_NEWDIR {newdir}; \
             MSYS2_ARG_CONV_EXCL='*' {cmd} /c mklink /J {blink} {sub} >/dev/null; \
             echo \"BLINK_RC=$?\"; {python_call}\"$P\" by-name SB {items}; \
             echo BY_NAME_PROBE_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            gone = q(&ws.join("gone.txt")),
            pygone = q(&ws.join("pygone.txt")),
            written = q(&ws.join("written.txt")),
            pyw = q(&ws.join("pywritten.txt")),
            new = q(&ws.join("new.txt")),
            pynew = q(&ws.join("pynew.txt")),
            newdir = q(&ws.join("newdir")),
            cmd = bash_single_quote(&path_for_bash(&cmd_exe)),
            blink = q(&ws.join("blink")),
            sub = q(&ws.join("bsub")),
            items =
                session_items.iter().map(|i| bash_single_quote(i)).collect::<Vec<_>>().join(" "),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(carveout.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mover = move_nameless_on_the_host(nameless_where, sig, done.clone());
        let output = bounded_command::output_bounded(cmd);
        done.store(true, std::sync::atomic::Ordering::Release);
        mover.join().expect("session mover");
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sb = drive_alias_results(&output.stdout);
        let got = |key: &str| sb.get(key).map(String::as_str).unwrap_or("<missing>");
        let want = |key: &str| host.get(key).map(String::as_str).unwrap_or("<missing>");
        if !output.stdout.contains("BY_NAME_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        for setup in [
            "W_GONE",
            "W_PYGONE",
            "W_WRITTEN",
            "W_PYW",
            "W_NEW",
            "W_PYNEW",
            "W_NEWDIR",
            "BLINK_RC",
        ] {
            let ok = if setup == "BLINK_RC" { "0" } else { "OK" };
            if got(setup) != ok {
                violations.push(format!("({label}) setup {setup}={}", got(setup)));
            }
        }

        // 1. Unchanged objects: the host's answer, field for field.
        for (l, _) in BY_NAME_UNCHANGED {
            let workspace_object = !BY_NAME_PASSTHROUGH.contains(&l);
            for class in BY_NAME_CLASS_KEYS {
                for via in ["NT", "W"] {
                    let key = format!("{l}_{via}_{class}");
                    let (s, h) = (got(&format!("SB_{key}")), want(&format!("HOST_{key}")));
                    let h = match (by_name_fields(h), workspace_object) {
                        // A workspace object's 128-bit id is its index
                        // zero-extended (§ 5.8 "File identity").
                        (Some(fields), true) if fields.contains_key("id128") => {
                            let id = fields.get("id").cloned().unwrap_or_default();
                            let want128 = zero_extended_id128(&id).unwrap_or_default();
                            h.split(',')
                                .map(|kv| {
                                    if kv.starts_with("id128=") {
                                        let tail = kv.find('/').map_or("", |i| &kv[i..]);
                                        format!("id128={want128}{tail}")
                                    } else {
                                        kv.to_string()
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(",")
                        }
                        _ => h.to_string(),
                    };
                    if s != h {
                        violations.push(format!(
                            "({label}) {key}: the sandbox reports `{s}`, the host `{h}`"
                        ));
                    }
                }
            }
            for check in ["NT_SHORT", "NT_BADCLASS", "W_SHORT"] {
                let key = format!("{l}_{check}");
                let (s, h) = (got(&format!("SB_{key}")), want(&format!("HOST_{key}")));
                if s != h {
                    violations.push(format!(
                        "({label}) {key}: the sandbox reports `{s}`, the host `{h}`"
                    ));
                }
            }
        }

        // 1b. A handle on a passed-through host object — a carve-out's, a
        //     read-only directory's, which the AgentHarborFS volume serves:
        //     every class the host's answer, field for field, its status
        //     where the host refuses (`FileStatLxInformation` without
        //     `FILE_READ_EA`).
        for l in BY_NAME_PASSTHROUGH {
            for class in BY_NAME_HANDLE_KEYS {
                let key = format!("{l}_{class}");
                let (s, h) = (got(&format!("SB_{key}")), want(&format!("HOST_{key}")));
                let host_answered = h.starts_with("OK:") || class == "H_STATLX";
                if !host_answered || s != h {
                    violations.push(format!(
                        "({label}) {key}: the sandbox reports `{s}`, the host `{h}`"
                    ));
                }
            }
        }

        // 1c. A handle whose object lost its name while it was held: what
        //     the host's handle on an object made the same way answers.
        if got("SB_NL_MOVED") != "OK" {
            violations.push(format!(
                "({label}) the nameless objects were not moved: {}",
                got("SB_NL_MOVED")
            ));
        }
        for (l, how, _, _) in BY_NAME_NAMELESS {
            if how == "pending" || how == "posix" {
                let set = format!("{l}_NL_SET");
                if got(&format!("SB_{set}")) != "OK" {
                    violations.push(format!("({label}) {set}={}", got(&format!("SB_{set}"))));
                }
            }
            for key in nameless_handle_keys(l) {
                let host_at = |k: &str| {
                    host_nameless_report
                        .get(&format!("HOST_{l}_{k}"))
                        .map(String::as_str)
                        .unwrap_or("<missing>")
                };
                if let Some(why) = nameless_difference(
                    host_at(&format!("PRE_{key}")),
                    host_at(key),
                    got(&format!("SB_{l}_PRE_{key}")),
                    got(&format!("SB_{l}_{key}")),
                ) {
                    violations.push(format!("({label}) {l} ({how}) {key}: {why}"));
                }
            }
        }

        // 2. Names that are not there, and a pending delete: the host's
        //    answers (a deleted file is a missing name).
        for (l, host_label) in [
            ("MISS", "MISS"),
            ("MISSP", "MISSP"),
            ("GONE", "MISS"),
            ("P", "P"),
        ] {
            let prefix = format!("HOST_{host_label}_");
            for (key, h) in host.iter().filter(|(k, _)| k.starts_with(&prefix)) {
                let rest = &key[prefix.len()..];
                let s = got(&format!("SB_{l}_{rest}"));
                if s != h {
                    violations.push(format!(
                        "({label}) {l}_{rest}: the sandbox reports `{s}`, the host `{h}`"
                    ));
                }
            }
        }

        // 3. Objects the session made or changed: by name as by handle.
        for l in ["WRITTEN", "NEW", "NEWDIR", "BLINK"] {
            for class in ["STAT", "BASIC"] {
                let nt = by_name_fields(got(&format!("SB_{l}_NT_{class}")));
                let handle = by_name_fields(got(&format!("SB_{l}_H_{class}")));
                let (Some(nt), Some(handle)) = (nt, handle) else {
                    violations.push(format!(
                        "({label}) {l}_{class}: by name `{}`, by handle `{}`",
                        got(&format!("SB_{l}_NT_{class}")),
                        got(&format!("SB_{l}_H_{class}"))
                    ));
                    continue;
                };
                // A link's placeholder is made by the open of the link
                // itself, after the query by name: only what describes the
                // link and its volume is compared.
                let fields: &[&str] = if l == "BLINK" {
                    &[
                        "id", "eof", "attr", "tag", "links", "devtype", "devchars", "serial",
                        "id128",
                    ]
                } else {
                    &[]
                };
                for (field, value) in &nt {
                    if !fields.is_empty() && !fields.contains(&field.as_str()) {
                        continue;
                    }
                    if handle.get(field) != Some(value) {
                        violations.push(format!(
                            "({label}) {l}_{class}.{field}: by name {value}, by handle {:?}",
                            handle.get(field)
                        ));
                    }
                }
            }
            for class in BY_NAME_CLASS_KEYS {
                // `GetFileInformationByName` is the same query.
                let nt = got(&format!("SB_{l}_NT_{class}"));
                let w = got(&format!("SB_{l}_W_{class}"));
                if by_name_fields(nt) != by_name_fields(w) || by_name_fields(w).is_none() {
                    violations.push(format!("({label}) {l}_{class}: NtQueryInformationByName `{nt}`, GetFileInformationByName `{w}`"));
                }
            }
            if got(&format!("SB_{l}_NT_CASE")) != "OK:flags=0/4" {
                violations.push(format!(
                    "({label}) {l}_NT_CASE={}",
                    got(&format!("SB_{l}_NT_CASE"))
                ));
            }
        }
        let field = |l: &str, f: &str| {
            by_name_fields(got(&format!("SB_{l}_NT_STAT"))).and_then(|m| m.get(f).cloned())
        };
        for (l, f, want_value) in [
            (
                "WRITTEN",
                "eof",
                format!("{:x}", "WRITTEN-BY-SESSION".len()),
            ),
            ("NEW", "eof", "3".to_string()),
            ("NEWDIR", "attr", "10".to_string()),
            ("BLINK", "attr", "410".to_string()),
            ("BLINK", "tag", "a0000003".to_string()),
        ] {
            if field(l, f).as_deref() != Some(want_value.as_str()) {
                violations.push(format!(
                    "({label}) {l}.{f}={:?}, want {want_value}",
                    field(l, f)
                ));
            }
        }
        if let Some(id) = field("NEW", "id").and_then(|i| u64::from_str_radix(&i, 16).ok()) {
            if !is_branch_node_index(id) {
                violations.push(format!("({label}) NEW.id={id:x} is not a branch node's"));
            }
        }

        // 4. Python's view.
        if python.is_some() {
            let py = |k: &str| got(&format!("PY_{k}"));
            let host_py = |k: &str| want(&format!("HPY_{k}"));
            // The host's 64-bit file index of py.txt: what the sandbox
            // reports as its `st_ino` (§ 5.8: a 128-bit id is the index
            // zero-extended; on NTFS the host's is that too).
            let host_index = by_name_fields(want("HOST_PYF_NT_STAT"))
                .and_then(|m| m.get("id").cloned())
                .unwrap_or_default();
            for (k, ino) in [("PYF_STAT", Some(host_index.as_str())), ("PYD_STAT", None)] {
                let (s, h) = (by_name_fields(py(k)), by_name_fields(host_py(k)));
                let (Some(mut s), Some(mut h)) = (s, h) else {
                    violations.push(format!(
                        "({label}) Python {k}: the sandbox `{}`, the host `{}`",
                        py(k),
                        host_py(k)
                    ));
                    continue;
                };
                if let Some(index) = ino {
                    if s.get("ino").map(String::as_str) != Some(index.trim_start_matches('0')) {
                        violations.push(format!(
                            "({label}) Python {k}.ino={:?}, the host file's index is {index}",
                            s.get("ino")
                        ));
                    }
                }
                s.remove("ino");
                h.remove("ino");
                if s != h {
                    violations.push(format!(
                        "({label}) Python {k}: the sandbox `{}`, the host `{}`",
                        py(k),
                        host_py(k)
                    ));
                }
            }
            for (k, want_value) in [
                ("PYGONE_STAT", "ERR:2"),
                ("PYGONE_EXISTS", "False"),
                ("PYF_EXISTS", "True"),
                ("PYD_EXISTS", "True"),
                ("PYNEW_EXISTS", "True"),
                ("DONE", "OK"),
            ] {
                if py(k) != want_value {
                    violations.push(format!("({label}) Python {k}={}, want {want_value}", py(k)));
                }
            }
            // A file the session wrote, and one it created: their new size.
            for (l, written) in [("PYW", "PY-WRITTEN"), ("PYNEW", "PYNEW")] {
                let size =
                    by_name_fields(py(&format!("{l}_STAT"))).and_then(|m| m.get("size").cloned());
                if size != Some(written.len().to_string()) {
                    violations.push(format!(
                        "({label}) Python {l}_STAT={}: the session wrote {} bytes",
                        py(&format!("{l}_STAT")),
                        written.len()
                    ));
                }
            }
            for l in ["PYF", "PYW", "PYNEW"] {
                let stat = by_name_fields(py(&format!("{l}_STAT")));
                let fstat = by_name_fields(py(&format!("{l}_FSTAT")));
                let same = |m: &Option<std::collections::BTreeMap<String, String>>| {
                    m.as_ref().map(|m| (m.get("ino").cloned(), m.get("dev").cloned()))
                };
                if same(&stat).is_none() || same(&stat) != same(&fstat) {
                    violations.push(format!(
                        "({label}) Python {l}: os.stat `{}` and os.fstat `{}` name different files",
                        py(&format!("{l}_STAT")),
                        py(&format!("{l}_FSTAT"))
                    ));
                }
            }
        }

        // Nothing the session did reached the host.
        for (name, content) in [
            ("gone.txt", Some("GONE")),
            ("pygone.txt", Some("PYGONE")),
            ("pend.txt", Some("PEND")),
            ("written.txt", Some("BEFORE")),
            ("pywritten.txt", Some("BEFORE")),
            ("new.txt", None),
            ("pynew.txt", None),
            ("newdir", None),
            ("blink", None),
        ] {
            let on_host = std::fs::read_to_string(ws.join(name)).ok();
            let present = ws.join(name).symlink_metadata().is_ok();
            if content.is_none() && present || content.is_some() && on_host.as_deref() != content {
                violations.push(format!(
                    "({label}) {name} on the host is {on_host:?}: the session reached the host"
                ));
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}, python: {:?}\n{}",
            output.status_code,
            capture.display(),
            python,
            sb.iter()
                .filter(|(k, _)| k.starts_with("SB_") || k.starts_with("PY_"))
                .map(|(k, v)| format!(
                    "  {k}={v}  (host {})",
                    want(&k.replacen("SB_", "HOST_", 1).replacen("PY_", "HPY_", 1))
                ))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The `drive_alias_probe listing-access` relations a directory the session
/// made must share with one the host made: whether an open only to read its
/// attributes, the reads by name after it, an open to list it, a create in
/// it and the listing move its last-access time.
const LISTING_ACCESS_RELATIONS: [&str; 6] = [
    "ATTR_OPEN",
    "AFTER_ATTR_OPEN",
    "LIST_OPEN",
    "CREATE",
    "LISTING",
    "HANDLE_AFTER_LISTING",
];

/// The names of the four times a `drive_alias_probe` `times` /
/// `listing-access` step reports, in its order.
const STEP_TIMES: [&str; 4] = ["creation", "access", "write", "change"];

/// The four times of a `drive_alias_probe` step (`<c>,<a>,<w>,<ch>`,
/// hexadecimal), or `None` for a step that failed or is missing.
fn step_times(report: &std::collections::BTreeMap<String, String>, key: &str) -> Option<[u64; 4]> {
    let fields: Vec<u64> = report
        .get(key)?
        .split(',')
        .map(|f| u64::from_str_radix(f, 16))
        .collect::<Result<_, _>>()
        .ok()?;
    fields.try_into().ok()
}

/// Which of the four times moved from each `listing-access` step `T<n-1>`
/// to `T<n>` of `<key>` (`T1` … `T6`), as `same` / `moved` per time —
/// what the host's own run on a directory made the same way is compared
/// with. `None` for a step missing from the report.
fn step_relations(
    report: &std::collections::BTreeMap<String, String>,
    key: &str,
) -> Vec<(String, Option<[&'static str; 4]>)> {
    (1..=6)
        .map(|n| {
            let relation = step_times(report, &format!("{key}_T{}", n - 1))
                .zip(step_times(report, &format!("{key}_T{n}")))
                .map(|(before, after)| {
                    std::array::from_fn(|i| {
                        if before[i] == after[i] {
                            "same"
                        } else {
                            "moved"
                        }
                    })
                });
            (format!("T{n}"), relation)
        })
        .collect()
}

/// **A directory is listed when a handle on it is read, not when it is
/// opened; an unchanged one reports the host directory's times**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, "A query by name";
/// § 5.8 "File size and times"; `agentharborfs-core`'s `DirListing`,
/// `copy_up_directory_chain`, `copy_up_root`).
///
/// On the host an open of a directory lists nothing; the file system
/// enumerates it when the program asks, and an enumeration is an access
/// that NTFS — with last-access updates on, the default on a system volume
/// — records in the directory's last-access time
/// (<https://learn.microsoft.com/windows/win32/sysinfo/file-times>). On the
/// interpose transport (§ 5.8 map on) and the WinFsp transport a sandboxed
/// `drive_alias_probe listing-access` reads a directory's four times by name
/// and by handle around an open only to read its attributes, an open to
/// list it, a create in it and the listing, and lists it through the handle
/// opened before the create:
///
///  * for a directory the session made, every one of those steps must move
///    the last-access time exactly when the same steps move it for a
///    directory the host made on the same volume (measured in the same run);
///  * for workspace directories the session has not changed — `kept`, the
///    nested `deep\inner`, and the workspace root — every step must move
///    each of the four times exactly when it moves them on the host for a
///    directory of that shape, and until the create the times by name and by
///    handle must be the host directory's own; a directory above one the
///    session works in (`deep`) must keep the host's times throughout;
///  * the listings must hold the file made after the open, as the host's do.
///
/// Until this test's commit every open of a directory listed it — the
/// interpose daemon's `windows_fd_open` and the WinFsp adapter's `open` both
/// call `FsCore::opendir`, which read the whole listing then — so on NTFS an
/// open to read a directory's attributes moved its last-access time, and a
/// query by handle reported a later one than the query by name before it
/// (`e2e_windows_sandbox_a_query_by_name_reports_what_the_host_does` failed
/// on every run whose temp directory was on NTFS), and on any volume a
/// listing missed the file made after the open. Until 2026-10-09 an open of
/// the workspace root reported the times its backstore copy was made with
/// at the session's start, and a create in it moved only those; and every
/// open of a directory, or create in one, asked the file system to create
/// the directories above it again (`std::fs::create_dir_all`), which on NTFS
/// moved their last-access time (`deep`'s).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_directory_is_listed_when_read_not_when_opened() {
    const TEST: &str = "a_directory_is_listed_when_read_not_when_opened";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let root = workspace.path();
        let ws = root.join("la");
        std::fs::create_dir_all(ws.join("kept")).expect("kept");
        std::fs::write(ws.join("kept").join("old.txt"), "OLD").expect("kept/old.txt");
        std::fs::create_dir_all(ws.join("deep").join("inner")).expect("deep/inner");
        std::fs::write(ws.join("deep").join("inner").join("old.txt"), "OLD")
            .expect("deep/inner/old.txt");

        // The host's answers, for directories made the same way on the same
        // volume (the suite's temp root holds both).
        let host_side = tempfile::tempdir().expect("host directory");
        let host_new = host_side.path().join("newdir");
        let host_kept = host_side.path().join("kept");
        let host_deep = host_side.path().join("deep");
        std::fs::create_dir_all(&host_kept).expect("host kept");
        std::fs::write(host_kept.join("old.txt"), "OLD").expect("host kept/old.txt");
        std::fs::create_dir_all(host_deep.join("inner")).expect("host deep/inner");
        std::fs::write(host_deep.join("inner").join("old.txt"), "OLD")
            .expect("host deep/inner/old.txt");
        // Apart from the session's reads, so a time the host gives an
        // object at its creation is not taken for one a step gave it.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut host =
            host_probe_report(&["mkdir".as_ref(), "HOST_MK".as_ref(), host_new.as_os_str()]);
        for (key, dir) in [
            ("HOST", &host_new),
            ("HOSTK", &host_kept),
            ("HOSTDI", &host_deep.join("inner")),
        ] {
            host.extend(host_probe_report(&[
                "listing-access".as_ref(),
                key.as_ref(),
                dir.as_os_str(),
            ]));
        }
        // The host workspace's own times, which the session must report for
        // what it has not changed, and must leave as they are.
        let host_times = |key: &str, dir: &std::path::Path| {
            host_probe_report(&["times".as_ref(), key.as_ref(), dir.as_os_str()])
        };
        let mut before = host_times("KEPT", &ws.join("kept"));
        before.extend(host_times("DEEP", &ws.join("deep")));
        before.extend(host_times("INNER", &ws.join("deep").join("inner")));

        let q = |p: &std::path::Path| bash_single_quote(&p.to_string_lossy());
        let script = format!(
            "P={probe}; \"$P\" mkdir W_NEWDIR {newdir}; \
             \"$P\" listing-access SB {newdir}; \"$P\" listing-access SBK {kept}; \
             \"$P\" times SBD_PRE {deep}; \"$P\" listing-access SBDI {inner}; \
             \"$P\" times SBD_POST {deep}; \"$P\" listing-access SBR {root}; \
             echo LISTING_ACCESS_DONE",
            probe = bash_single_quote(&path_for_bash(&probe)),
            newdir = q(&ws.join("newdir")),
            kept = q(&ws.join("kept")),
            deep = q(&ws.join("deep")),
            inner = q(&ws.join("deep").join("inner")),
            root = q(root),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(root);
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sb = drive_alias_results(&output.stdout);
        let got = |key: &str| sb.get(key).map(String::as_str).unwrap_or("<missing>");
        let want = |key: &str| host.get(key).map(String::as_str).unwrap_or("<missing>");

        if !output.stdout.contains("LISTING_ACCESS_DONE") || got("W_NEWDIR") != "OK" {
            violations.push(format!(
                "({label}) the probe script did not run (W_NEWDIR={})",
                got("W_NEWDIR")
            ));
        }
        if want("HOST_MK") != "OK" {
            violations.push(format!(
                "(host) mkdir {}: {}",
                host_new.display(),
                want("HOST_MK")
            ));
        }
        for (side, report, failed) in [
            ("host", &host, "HOST_FAIL"),
            ("host", &host, "HOSTK_FAIL"),
            ("host", &host, "HOSTDI_FAIL"),
            (label, &sb, "SB_FAIL"),
            (label, &sb, "SBK_FAIL"),
            (label, &sb, "SBDI_FAIL"),
            (label, &sb, "SBR_FAIL"),
        ] {
            if let Some(v) = report.get(failed) {
                violations.push(format!("({side}) {failed}={v}"));
            }
        }
        for relation in LISTING_ACCESS_RELATIONS {
            let (s, h) = (
                got(&format!("SB_{relation}")),
                want(&format!("HOST_{relation}")),
            );
            if s != h {
                violations.push(format!(
                    "({label}) a directory the session made: {relation} — the last-access \
                     time is `{s}` in the sandbox, `{h}` on the host"
                ));
            }
        }
        for (key, host_key, names) in [
            ("SB_NAMES", "HOST_NAMES", "late.txt"),
            ("SBK_NAMES", "HOSTK_NAMES", "late.txt,old.txt"),
            ("SBDI_NAMES", "HOSTDI_NAMES", "late.txt,old.txt"),
        ] {
            if got(key) != names || want(host_key) != names {
                violations.push(format!(
                    "({label}) {key}: the listing through the handle opened before \
                     `late.txt` was made is `{}` in the sandbox, `{}` on the host; \
                     both must be `{names}`",
                    got(key),
                    want(host_key)
                ));
            }
        }

        // Unchanged directories: each step moves each time exactly as it
        // does on the host for a directory of that shape — a directory with
        // a file in it (`kept`, and the root, whose host counterpart differs
        // only in what else it holds), one inside another (`deep\inner`).
        for (what, key, host_key) in [
            ("kept", "SBK", "HOSTK"),
            (r"deep\inner", "SBDI", "HOSTDI"),
            ("the workspace root", "SBR", "HOSTK"),
        ] {
            for ((step, s), (_, h)) in
                step_relations(&sb, key).into_iter().zip(step_relations(&host, host_key))
            {
                if s != h {
                    violations.push(format!(
                        "({label}) {what}, an unchanged directory: from {step} back, the \
                         {STEP_TIMES:?} are {s:?} in the sandbox, {h:?} on the host"
                    ));
                }
            }
        }
        // …and until the create, by name and by handle, they are the host
        // directory's own. (The root's are read when the session starts,
        // after the host has made what it makes in the workspace for it.)
        for (what, key, host_key) in [("kept", "SBK", "KEPT"), (r"deep\inner", "SBDI", "INNER")] {
            let host_own = step_times(&before, host_key);
            for step in ["T0", "T1", "T2", "T3"] {
                let session = step_times(&sb, &format!("{key}_{step}"));
                if session.is_none() || session != host_own {
                    violations.push(format!(
                        "({label}) {what}, an unchanged directory: {step} ({}) reports {session:x?}, \
                         the host directory has {host_own:x?} ({STEP_TIMES:?})",
                        if step == "T1" { "by handle" } else { "by name" }
                    ));
                }
            }
        }
        // A directory above one the session works in keeps the host's times,
        // as the host's own `deep` does through the same steps.
        let host_deep_own = step_times(&before, "DEEP");
        for step in ["SBD_PRE", "SBD_POST"] {
            let session = step_times(&sb, step);
            if session.is_none() || session != host_deep_own {
                violations.push(format!(
                    "({label}) deep, above the directory the session worked in: {step} \
                     reports {session:x?}, the host directory has {host_deep_own:x?} \
                     ({STEP_TIMES:?})"
                ));
            }
        }

        // Nothing the session did reached the host: the workspace holds what
        // it held, and its directories' creation, write and change times are
        // the ones they had (the session's reads of them may move their
        // last-access times, as any reader's do).
        if ws.join("newdir").symlink_metadata().is_ok()
            || ws.join("kept").join("late.txt").exists()
            || ws.join("deep").join("inner").join("late.txt").exists()
            || root.join("late.txt").exists()
        {
            violations.push(format!("({label}) the session reached the host workspace"));
        }
        let mut after = host_times("KEPT", &ws.join("kept"));
        after.extend(host_times("DEEP", &ws.join("deep")));
        after.extend(host_times("INNER", &ws.join("deep").join("inner")));
        for key in ["KEPT", "DEEP", "INNER"] {
            let (b, a) = (step_times(&before, key), step_times(&after, key));
            let unchanged = |t: Option<[u64; 4]>| t.map(|t| [t[0], t[2], t[3]]);
            if unchanged(b).is_none() || unchanged(b) != unchanged(a) {
                violations.push(format!(
                    "({label}) the host's {key} directory: {b:x?} before the session, {a:x?} \
                     after ({STEP_TIMES:?})"
                ));
            }
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            sb.iter()
                .filter(|(k, _)| k.starts_with("SB"))
                .map(|(k, v)| format!("  {k}={v}"))
                .chain(host.iter().map(|(k, v)| format!("  (host) {k}={v}")))
                .chain(before.iter().map(|(k, v)| format!("  (host workspace before) {k}={v}")))
                .chain(after.iter().map(|(k, v)| format!("  (host workspace after) {k}={v}")))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The pm issue a rename cell of `rename_probe` that does not yet behave as
/// on the host is recorded in, for class `class` (`WS`, `WSB`, `CARVE`) and
/// the cell `rest` (`<API>_<SRC>_<TGT>[_<what>]`); `None` for every cell that
/// must.
fn rename_known_gap(class: &str, rest: &str) -> Option<&'static str> {
    const SHARE_MODES: &str = "agent-harbor-pm issues/2026-10-08-a-workspace-open-that-does-not-share-delete-does-not-stop-a-posix-rename-replacing-it.md";
    const CARVE_OUT: &str = "agent-harbor-pm issues/2026-10-08-a-rename-in-a-carve-out-is-judged-by-the-winfsp-volume-not-by-the-host.md";
    const FIND_SPELLING: &str = "agent-harbor-pm issues/2026-10-08-findfirstfilew-of-a-workspace-name-spelled-in-another-case-reports-that-spelling.md";
    let mut parts = rest.splitn(4, '_');
    let (api, _src, target) = (parts.next()?, parts.next()?, parts.next()?);
    match class {
        // The spelling a name is stored with is read with `FindFirstFileW`
        // of the name spelled in another case.
        "WS" | "WSB" if target == "OCASE" && rest.ends_with("_DST") => Some(FIND_SPELLING),
        "WS" | "WSB" if matches!(api, "SFIXRP" | "NTXRP") && target == "OPENX" => Some(SHARE_MODES),
        "CARVE" if api.starts_with("SFIX") || api.starts_with("NTX") => Some(CARVE_OUT),
        "CARVE" if target == "DPF" => Some(CARVE_OUT),
        "CARVE"
            if matches!(api, "MFX0" | "MFXC" | "MF" | "MFP0" | "SFI0" | "NT0")
                && matches!(target, "OPEN" | "OPENX") =>
        {
            Some(CARVE_OUT)
        }
        "CARVE" if api == "NTR" && target == "ROF" => Some(CARVE_OUT),
        _ => None,
    }
}

/// Every file under `dir` (relative path, `/`-separated) and its content,
/// and every directory (`<path>/`): what is on the host there.
fn tree_snapshot(dir: &std::path::Path) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if path.is_dir() {
                out.insert(format!("{rel}/"), String::new());
                stack.push(path);
            } else {
                out.insert(rel, std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    out
}

/// Clear the read-only attribute of everything `rename_probe seed` made
/// read-only under `dir`, so the temporary directory can be removed.
fn clear_read_only(dir: &std::path::Path) {
    for rel in tree_snapshot(dir).into_keys() {
        let path = dir.join(rel.trim_end_matches('/'));
        if let Ok(meta) = std::fs::metadata(&path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(&path, perms);
            }
        }
    }
}

/// Whether a rename result is a refusal of a change the class may not make.
fn rename_refused(result: &str) -> bool {
    matches!(
        result,
        "ERR:5" | "ERR:open:5" | "ERR:hold:5" | "ERR:0xc0000022"
    )
}

/// The entries of a [`tree_snapshot`] of a workspace that are its own, not
/// git's. The session's temporary directory is not among them: it is made
/// in the branch, never in the host workspace
/// ([`e2e_windows_sandbox_session_leaves_the_host_workspace_root_untouched`]).
fn workspace_entries(
    tree: std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    tree.into_iter().filter(|(k, _)| !k.starts_with(".git/")).collect()
}

/// **A rename replaces an existing name only when the caller asks, and then
/// by NTFS's rules, as on the host** (`Local-Sandboxing-on-Windows.md`
/// § 1.2 transparency; `MoveFileExW`,
/// <https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-movefileexw>;
/// `FILE_RENAME_INFORMATION{,_EX}`,
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>).
///
/// `rename_probe run` renames with every API and flag combination —
/// `MoveFileExW` (no flags, `MOVEFILE_REPLACE_EXISTING`,
/// `MOVEFILE_COPY_ALLOWED` as the C runtime's `rename` passes), `MoveFileW`,
/// `MoveFileWithProgressW`, `SetFileInformationByHandle(FileRenameInfo{,Ex})`
/// and `NtSetInformationFile(FileRenameInformation{,Ex})` with and without
/// replace, POSIX semantics and ignore-read-only — a file and a directory
/// holding a file onto a missing name, a file, a read-only file, an empty
/// and a non-empty directory, a delete-pending file, a file held open with
/// and without `FILE_SHARE_DELETE`, its own name in another case and another
/// file's name in another case; and reports each result, what an open of
/// the target held across the rename reads, and what both names hold before
/// and after. On the interpose transport (§ 5.8 map on) and the WinFsp
/// transport, in a workspace directory seeded on the host (`WS`) and one the
/// session made (`WSB`), and in a `--mount-rw` carve-out (`CARVE`), every
/// answer is the host's for identical objects but the cells
/// [`rename_known_gap`] names; in a read-only directory (`RO`) every rename
/// is refused and changes nothing. A move between the workspace and a
/// read-only directory (`XWR`, `XRW`) writes to the read-only directory and
/// is refused; one between the workspace and a carve-out (`XWC`, `XCW`) is
/// refused today (agent-harbor-pm
/// `issues/2026-10-08-a-move-between-the-workspace-and-a-carve-out-is-refused.md`):
/// each must either do what the host does or be refused and change nothing.
/// The host workspace and the read-only directory are unchanged afterwards.
/// This test runs the workspace classes;
/// [`e2e_windows_sandbox_a_rename_outside_the_workspace_replaces_only_as_on_the_host`]
/// the others.
///
/// Measured before the fix, on `agents` @ e8fa7e428 (both transports alike):
/// 469 of the 1152 cells of each workspace class differed from the host —
/// every rename that may not replace replaced a file, a directory replaced
/// an empty directory, a replacing rename replaced a read-only and an open
/// file, a file onto a directory's name failed `ERROR_ACCESS_DENIED` where
/// the host collides, a directory onto a file failed `ERROR_DIRECTORY`
/// (267), and a case-only rename left a file unreadable
/// (issue `2026-10-07-a-rename-that-may-not-replace-replaces-an-existing-workspace-object`, fixed in `aab5cb9cc3`,
/// closed by this test's commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_rename_replaces_only_as_on_the_host() {
    rename_matrix_against_the_host("a_rename_replaces_only_as_on_the_host", false);
}

/// [`e2e_windows_sandbox_a_rename_replaces_only_as_on_the_host`] in a
/// `--mount-rw` carve-out (`CARVE`) and a read-only directory (`RO`), and for
/// moves between the workspace and each (`XWC`, `XCW`, `XWR`, `XRW`); a test
/// of its own so that each stays within the suite's per-test budget.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_a_rename_outside_the_workspace_replaces_only_as_on_the_host() {
    rename_matrix_against_the_host(
        "a_rename_outside_the_workspace_replaces_only_as_on_the_host",
        true,
    );
}

/// The body of the two rename-matrix tests: the workspace classes (`WS`,
/// `WSB`), or with `outside` the carve-out, read-only and cross classes.
fn rename_matrix_against_the_host(test: &str, outside: bool) {
    const CROSS: [&str; 4] = ["XWC", "XCW", "XWR", "XRW"];
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(test, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_rename_probe"));
    assert!(
        probe.exists(),
        "rename_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    let run_probe = |args: &[&std::ffi::OsStr]| -> std::collections::BTreeMap<String, String> {
        let mut cmd = Command::new(&probe);
        cmd.args(args);
        drive_alias_results(&bounded_command::output_bounded(cmd).stdout)
    };
    let seed = |src: &std::path::Path, dst: &std::path::Path, set: &str| {
        let seeded = run_probe(&[
            "seed".as_ref(),
            src.as_os_str(),
            dst.as_os_str(),
            set.as_ref(),
        ]);
        assert_eq!(
            seeded.get("SEED").map(String::as_str),
            Some("OK"),
            "rename_probe seed {} {} {set}",
            src.display(),
            dst.display()
        );
    };

    // The host's answers, on identical objects: the full set in one
    // directory, the cross set between two.
    let host_root = tempfile::tempdir().expect("host scratch");
    let host_ws = host_root.path().join("ws");
    std::fs::create_dir_all(&host_ws).expect("host ws");
    seed(&host_ws, &host_ws, "full");
    let mut host = run_probe(&[
        "run".as_ref(),
        "WS".as_ref(),
        host_ws.as_os_str(),
        host_ws.as_os_str(),
        "full".as_ref(),
    ]);
    for key in CROSS.iter().filter(|_| outside) {
        let (a, b) = (
            host_root.path().join(key).join("a"),
            host_root.path().join(key).join("b"),
        );
        std::fs::create_dir_all(&a).expect("cross a");
        std::fs::create_dir_all(&b).expect("cross b");
        seed(&a, &b, "cross");
        host.extend(run_probe(&[
            "run".as_ref(),
            key.as_ref(),
            a.as_os_str(),
            b.as_os_str(),
            "cross".as_ref(),
        ]));
    }
    clear_read_only(host_root.path());
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    // The host run did what the cells say, or the comparison proves nothing.
    for (key, want) in [
        ("WS_MFX0_F_FILE", "ERR:183"),
        ("WS_MFXR_F_FILE", "OK"),
        ("WS_MFXR_F_EDIR", "ERR:5"),
        ("WS_MFXR_F_ROF", "ERR:5"),
        ("WS_MFXR_F_OPEN", "ERR:5"),
        ("WS_NTXRP_F_OPEN", "OK"),
        ("WS_MF_F_CASE", "OK"),
        ("XWC_MFX0_F_MISS", "OK"),
    ] {
        if key.starts_with('X') && !outside {
            continue;
        }
        let got = host.get(key).map(String::as_str);
        if got != Some(want) {
            violations.push(format!(
                "(host) {key}={got:?}: the host should answer {want}"
            ));
        }
    }

    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let carveout = tempfile::tempdir().expect("carve-out");
        let readonly = tempfile::tempdir().expect("read-only dir");
        let (ws_m, ws_b, carve_m, ro_m) = (
            workspace.path().join("m"),
            workspace.path().join("b"),
            carveout.path().join("m"),
            readonly.path().join("m"),
        );
        let seeded: Vec<&PathBuf> = if outside {
            vec![&carve_m, &ro_m]
        } else {
            vec![&ws_m]
        };
        for dir in seeded {
            std::fs::create_dir_all(dir).expect("class dir");
            seed(dir, dir, "full");
        }
        // (key, source directory, target directory) of each cross set.
        let cross: [(&str, PathBuf, PathBuf); 4] = [
            (
                "XWC",
                workspace.path().join("xwc"),
                carveout.path().join("xwc"),
            ),
            (
                "XCW",
                carveout.path().join("xcw"),
                workspace.path().join("xcw"),
            ),
            (
                "XWR",
                workspace.path().join("xwr"),
                readonly.path().join("xwr"),
            ),
            (
                "XRW",
                readonly.path().join("xrw"),
                workspace.path().join("xrw"),
            ),
        ];
        for (_, src, dst) in cross.iter().filter(|_| outside) {
            std::fs::create_dir_all(src).expect("cross src");
            std::fs::create_dir_all(dst).expect("cross dst");
            seed(src, dst, "cross");
        }
        let ws_before = workspace_entries(tree_snapshot(workspace.path()));
        let ro_before = tree_snapshot(readonly.path());

        let q = |p: &std::path::Path| bash_single_quote(&p.to_string_lossy());
        let mut script = format!("P={}; ", bash_single_quote(&path_for_bash(&probe)));
        if outside {
            script.push_str(&format!(
                "\"$P\" run CARVE {c} {c} full; \"$P\" run RO {r} {r} full; ",
                c = q(&carve_m),
                r = q(&ro_m),
            ));
        } else {
            script.push_str(&format!(
                "\"$P\" run WS {m} {m} full; mkdir -p {b}; \"$P\" seed {bw} {bw} full; \
                 \"$P\" run WSB {bw} {bw} full; ",
                m = q(&ws_m),
                b = bash_single_quote(&path_for_bash(&ws_b)),
                bw = q(&ws_b),
            ));
        }
        for (key, src, dst) in cross.iter().filter(|_| outside) {
            script.push_str(&format!("\"$P\" run {key} {} {} cross; ", q(src), q(dst)));
        }
        script.push_str("echo RENAME_PROBE_DONE");
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(carveout.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{test}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("RENAME_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        if !outside && sandboxed.get("SEED").map(String::as_str) != Some("OK") {
            violations.push(format!(
                "({label}) the session could not seed its own directory: {:?}",
                sandboxed.get("SEED")
            ));
        }
        let got = |key: &str| sandboxed.get(key).map(String::as_str).unwrap_or("<missing>");
        let mut lines = Vec::new();
        let mut gaps = 0usize;
        for (host_key, want) in &host {
            let Some(rest) = host_key.strip_prefix("WS_") else {
                continue;
            };
            // The workspace (seeded on the host, and made in the session)
            // and the carve-out answer as the host does.
            let classes: &[&str] = if outside { &["CARVE"] } else { &["WS", "WSB"] };
            for &class in classes {
                let key = format!("{class}_{rest}");
                let sandbox = got(&key);
                if sandbox == want {
                    continue;
                }
                if let Some(issue) = rename_known_gap(class, rest) {
                    gaps += 1;
                    lines.push(format!(
                        "  {key}: host={want} sandbox={sandbox} (known gap: {issue})"
                    ));
                    continue;
                }
                lines.push(format!("  {key}: host={want} sandbox={sandbox}"));
                violations.push(format!(
                    "({label}) {key}: the sandbox reports `{sandbox}`, the host `{want}`"
                ));
            }
            if !outside {
                continue;
            }
            // The read-only directory reads as the host does and refuses
            // every rename, which changes nothing.
            let key = format!("RO_{rest}");
            let sandbox = got(&key);
            let fine = if rest.contains("_BEFORE_") || rest.ends_with("_HELD") {
                sandbox == want
            } else if let Some(case) = rest.strip_suffix("_SRC") {
                sandbox == got(&format!("RO_{case}_BEFORE_SRC"))
            } else if let Some(case) = rest.strip_suffix("_DST") {
                sandbox == got(&format!("RO_{case}_BEFORE_DST"))
            } else {
                rename_refused(sandbox)
            };
            if !fine {
                violations.push(format!(
                    "({label}) {key}: the read-only directory reports `{sandbox}` (host \
                     `{want}`): a rename there must be refused and change nothing"
                ));
            }
        }
        // A move between two classes does what the host does, or is refused
        // and changes nothing.
        for (host_key, want) in &host {
            let Some((class, rest)) = host_key.split_once('_') else {
                continue;
            };
            if !outside || !CROSS.contains(&class) {
                continue;
            }
            if rest.contains("_BEFORE_") {
                if got(host_key) != want {
                    violations.push(format!(
                        "({label}) {host_key}: the sandbox reads `{}`, the host `{want}`",
                        got(host_key)
                    ));
                }
                continue;
            }
            if rest.ends_with("_SRC") || rest.ends_with("_DST") || rest.ends_with("_HELD") {
                continue;
            }
            let sandbox = got(host_key);
            // A refusal, whatever its code: the moves the host makes are
            // refused today (see the doc comment).
            let refused = sandbox.starts_with("ERR:") && sandbox != want;
            if refused {
                gaps += 1;
            } else if sandbox != want {
                violations.push(format!(
                    "({label}) {host_key}: the sandbox reports `{sandbox}`, the host `{want}`"
                ));
            }
            for what in ["SRC", "DST"] {
                let key = format!("{host_key}_{what}");
                let expected = if refused {
                    got(&format!("{host_key}_BEFORE_{what}"))
                } else {
                    host.get(&key).map(String::as_str).unwrap_or("<missing>")
                };
                if got(&key) != expected {
                    violations.push(format!(
                        "({label}) {key}: `{}` after the move, expected `{expected}`",
                        got(&key)
                    ));
                }
            }
        }
        // Isolation: the host workspace and the read-only directory are as
        // they were; nothing the session made reached the host.
        let ws_after = workspace_entries(tree_snapshot(workspace.path()));
        if ws_after != ws_before {
            violations.push(format!(
                "({label}) the session changed the host workspace ({} entries before, {} after)",
                ws_before.len(),
                ws_after.len()
            ));
        }
        if tree_snapshot(readonly.path()) != ro_before {
            violations.push(format!(
                "({label}) the session changed the read-only directory"
            ));
        }
        for dir in [workspace.path(), carveout.path(), readonly.path()] {
            clear_read_only(dir);
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}, {gaps} known-gap cell(s)\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{test}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{test}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// The objects `drive_alias_probe meta` reports on (its `META_OBJECTS`).
const META_LABELS: [&str; 9] = [
    "HOST", "TRUNC", "EXT", "APP", "OVER", "CLOSED", "OPEN", "SUB", "JN",
];

/// The classes `drive_alias_probe meta` reads each object through, the open
/// (`HANDLE`) last.
const META_CLASSES: [&str; 15] = [
    "FIND",
    "FINDBASIC",
    "FINDLARGE",
    "FINDA",
    "DIR1",
    "DIR2",
    "DIR3",
    "DIR37",
    "DIR38",
    "DIR60",
    "DIR63",
    "DIREX37",
    "ATTREX",
    "NTFULL",
    "HANDLE",
];

/// The fields of a `drive_alias_probe meta` answer, in order.
const META_FIELDS: [&str; 6] = [
    "size",
    "allocation",
    "creation",
    "access",
    "write",
    "change",
];

/// The fields of a `drive_alias_probe meta` answer (`OK:<a>/<b>/…`, `-`
/// for a field the class does not carry); `None` for a failed call.
fn meta_fields(answer: &str) -> Option<Vec<Option<u64>>> {
    let fields = answer.strip_prefix("OK:")?;
    Some(fields.split('/').map(|f| f.parse().ok()).collect())
}

/// Seed the directory `drive_alias_probe meta` works in: the files it
/// changes, with their first content, a directory and a junction to it.
fn meta_fixture_dir(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("sub")).expect("sub");
    std::fs::write(dir.join("sub").join("inner.txt"), b"INNER").expect("inner");
    for (name, content) in [
        ("host.txt", "HOST1"),
        ("trunc.txt", "TRUNCATED"),
        ("ext.txt", "EXT"),
        ("app.txt", "APP12"),
        ("over.txt", "OVERWRITE"),
    ] {
        std::fs::write(dir.join(name), content).expect("seed file");
    }
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let mut mklink = Command::new(PathBuf::from(system_root).join("System32").join("cmd.exe"));
    mklink.args(["/c", "mklink", "/J"]).arg(dir.join("jn")).arg(dir.join("sub"));
    let output = bounded_command::output_bounded(mklink);
    assert!(
        dir.join("jn").join("inner.txt").exists(),
        "mklink /J failed: {} {}",
        output.stdout,
        output.stderr
    );
}

/// The differences between what the sandbox and the host report for one
/// object read through one class (`<pass>_<obj>_<class>`), each answer with
/// its open's: the outcome and the size exactly, and the allocation size and
/// each time by whether it agrees with what the open of the same object
/// reports. The times of two different files cannot be equal, nor the
/// allocations of a file and its copy in the session backstore (a block
/// clone may allocate differently), but whether a class reports what an open
/// reports is a property of the file system the sandbox must share (an NTFS
/// or ReFS listing reports a file still being written as its directory
/// entry last recorded it, for one); and a value the host reports as
/// non-zero is never 0 in the sandbox.
///
/// Where the host's listing lags its own open (a file still being written),
/// the sandbox may report either the host's lagging size or what its own
/// open reports: when the file system brings a directory entry up to date is
/// its own business, and the sandbox's copy has had other handles opened
/// and closed on it. With `copied_by_the_open`, the object is listed before
/// the open that copies it up into the backstore: the allocation of the copy
/// is the backstore's (a block clone allocates whole clusters), so the
/// listing's allocation is not compared with the open's — a known difference
/// (`Local-Sandboxing-on-Windows.md` § 5.8 "File size and times").
fn meta_cell_violations(
    name: &str,
    host: (&str, &str),
    sandbox: (&str, &str),
    copied_by_the_open: bool,
) -> Vec<String> {
    let (host_answer, host_open) = host;
    let (got, got_open) = sandbox;
    let (Some(want), Some(have)) = (meta_fields(host_answer), meta_fields(got)) else {
        return if host_answer == got {
            Vec::new()
        } else {
            vec![format!(
                "{name}: the sandbox reports `{got}`, the host `{host_answer}`"
            )]
        };
    };
    let want_open = meta_fields(host_open).unwrap_or_default();
    let have_open = meta_fields(got_open).unwrap_or_default();
    let mut out = Vec::new();
    for (i, field) in META_FIELDS.iter().enumerate() {
        let w = want.get(i).copied().flatten();
        let h = have.get(i).copied().flatten();
        let host_open_value = want_open.get(i).copied().flatten();
        let sandbox_open_value = have_open.get(i).copied().flatten();
        if i == 0 {
            let lags = w != host_open_value && h == sandbox_open_value;
            if w != h && !lags {
                out.push(format!(
                    "{name} {field}: the sandbox reports {h:?}, the host {w:?}"
                ));
            }
            continue;
        }
        if i == 1 && copied_by_the_open {
            if h.is_some() != w.is_some() || (h == Some(0) && w != Some(0)) {
                out.push(format!(
                    "{name} {field}: the sandbox reports {h:?}, the host {w:?}"
                ));
            }
            continue;
        }
        let host_agrees = w.is_some() && w == want_open.get(i).copied().flatten();
        let sandbox_agrees = h.is_some() && h == have_open.get(i).copied().flatten();
        let zeroed = h == Some(0) && w != Some(0);
        if w.is_some() != h.is_some() || host_agrees != sandbox_agrees || zeroed {
            out.push(format!(
                "{name} {field}: the sandbox reports {h:?} (its open {:?}), the host {w:?} (its open {:?})",
                have_open.get(i).copied().flatten(),
                want_open.get(i).copied().flatten(),
            ));
        }
    }
    out
}

/// The directories `drive_alias_probe dots` lists in `dir`: `empty`, `full`
/// (holding `a.txt` and `!b.txt`, which sorts before `.`) and `gone` (which
/// the probe removes and lists through an open). Each made a little after
/// `dir` and before its entries, so that a directory's times and its
/// parent's differ.
fn dots_fixture(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).expect("dots dir");
    std::thread::sleep(std::time::Duration::from_millis(30));
    for name in ["empty", "full", "gone"] {
        std::fs::create_dir(dir.join(name)).expect("dots fixture dir");
    }
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(dir.join("full").join("a.txt"), b"a").expect("a.txt");
    std::fs::write(dir.join("full").join("!b.txt"), b"b").expect("!b.txt");
}

/// The root of the drive `path` is on (`D:\`).
fn drive_root_of(path: &std::path::Path) -> String {
    let s = path.to_string_lossy();
    let drive = s.split_once(':').map_or("C", |(drive, _)| drive);
    format!(r"{drive}:\")
}

/// The arguments of `drive_alias_probe dots D …` for the [`dots_fixture`]
/// in `dots` (`E`, `F`, `M` — made by the caller — and `G`), the workspace
/// root `TOP`, the drive root `ROOT`, and the fixtures of a carve-out
/// (`CO_`) and a directory outside the workspace (`RO_`, which is
/// read-only, so nothing in it is removed).
fn dots_probe_args(
    dots: &std::path::Path,
    top: &std::path::Path,
    drive_root: &str,
    carveout: Option<&std::path::Path>,
    outside: Option<&std::path::Path>,
) -> Vec<String> {
    let at = |dir: &std::path::Path, name: &str| dir.join(name).to_string_lossy().into_owned();
    let mut args = vec![
        "dots".to_string(),
        "D".to_string(),
        format!("E={}", at(dots, "empty")),
        format!("F={}", at(dots, "full")),
        format!("M={}", at(dots, "made")),
        format!("G=removed:{}", at(dots, "gone")),
        format!("TOP={}", top.to_string_lossy()),
        format!("ROOT={drive_root}"),
    ];
    if let Some(carveout) = carveout {
        args.push(format!("CO_E={}", at(carveout, "empty")));
        args.push(format!("CO_F={}", at(carveout, "full")));
        args.push(format!("CO_G=removed:{}", at(carveout, "gone")));
    }
    if let Some(outside) = outside {
        args.push(format!("RO_E={}", at(outside, "empty")));
        args.push(format!("RO_F={}", at(outside, "full")));
    }
    args
}

/// The host run of `dots` must itself list as NTFS and ReFS do, or the
/// comparison proves nothing: `.` and `..` first in a directory, neither
/// in the drive's root.
fn dots_host_sanity(host: &std::collections::BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (key, want) in [
        ("D_E_FIND", "OK:.,.."),
        ("D_E_NT", "OK:.,.."),
        ("D_F_FIND", "OK:.,..,*"),
        ("D_G_RMDIR", "OK"),
        ("D_G_NT", "OK:.,.."),
        ("D_ROOT_FIND", "OK:*"),
    ] {
        let got = host.get(key).map(String::as_str).unwrap_or("<missing>");
        if got != want {
            out.push(format!(
                "(host) {key}={got}: the host run should read {want}"
            ));
        }
    }
    out
}

/// The pm issue a `drive_alias_probe dots` result that does not yet read as
/// on the host is recorded in — or the known difference of the spec — for
/// the result `key` (`D_<LABEL>_<WHAT>`) the sandbox answers `got` and the
/// host `want`; `None` for every result that must match.
fn dots_known_gap(key: &str, want: &str, got: &str) -> Option<&'static str> {
    const REMOVED_WORKSPACE_DIR: &str = "agent-harbor-pm issues/2026-10-10-a-workspace-directory-removed-while-open-cannot-be-listed-through-the-open-on-the-interpose-shim.md";
    const WINFSP_PATTERNS: &str = "agent-harbor-pm issues/2026-10-10-winfsps-driver-matches-a-directory-query-pattern-entry-by-entry.md";
    const DELETED_DOT_DOT: &str = "Local-Sandboxing-on-Windows.md § 5.8 \"Directory listings\": NTFS reports the `..` of a removed directory as `$Extend\\$Deleted`";
    let rest = key.strip_prefix("D_")?;
    let outside = rest.starts_with("CO_") || rest.starts_with("RO_") || rest.starts_with("ROOT_");
    // A workspace directory removed while open lists through the open on
    // neither transport (the interpose shim lists it on both).
    if rest.starts_with("G_") && key != "D_G_RMDIR" {
        return Some(REMOVED_WORKSPACE_DIR);
    }
    if key.ends_with("_DOTDOT") && want.starts_with("attrs=0x16,") && got.contains(",id=parent,") {
        return Some(DELETED_DOT_DOT);
    }
    // The WinFsp driver matches a scan's pattern against each entry itself.
    let pattern =
        key.ends_with("_PAT_DOT") || key.ends_with("_PAT_DOTDOT") || key.ends_with("_PAT_Q");
    if outside && (pattern || key.ends_with("_NOMATCH")) {
        return Some(WINFSP_PATTERNS);
    }
    None
}

/// Every `drive_alias_probe dots` result of the session (`sandboxed`) that
/// differs from the host's (`host`) but for [`dots_known_gap`]s, and a line
/// per result for the test's context. A carve-out's (`D_CO_<L>_…`) and an
/// outside directory's (`D_RO_<L>_…`) are compared with the host's
/// workspace-shaped `D_<L>_…`.
fn dots_violations(
    label: &str,
    host: &std::collections::BTreeMap<String, String>,
    sandboxed: &std::collections::BTreeMap<String, String>,
) -> (Vec<String>, Vec<String>) {
    let mut violations = Vec::new();
    let mut lines = Vec::new();
    let mut compared = 0;
    for (key, got) in sandboxed.iter().filter(|(k, _)| k.starts_with("D_")) {
        let rest = &key["D_".len()..];
        let host_key = match rest.split_once('_') {
            Some(("CO" | "RO", rest)) => format!("D_{rest}"),
            _ => key.clone(),
        };
        let want = host.get(&host_key).map(String::as_str).unwrap_or("<missing>");
        compared += 1;
        lines.push(format!("  {key}: host={want} sandbox={got}"));
        if got == want {
            continue;
        }
        match dots_known_gap(key, want, got) {
            Some(issue) => lines.push(format!("    known gap: {issue}")),
            None => violations.push(format!(
                "({label}) {key}: the sandbox lists `{got}`, the host `{want}`"
            )),
        }
    }
    for key in host.keys().filter(|k| k.starts_with("D_")) {
        if !sandboxed.contains_key(key) {
            violations.push(format!(
                "({label}) {key}: the sandbox reports no such result"
            ));
        }
    }
    if compared == 0 {
        violations.push(format!("({label}) `dots` reported nothing"));
    }
    (violations, lines)
}

/// **Every listing and by-name query of a workspace object reports the size,
/// allocation size and times an open of it reports, as on the host**
/// (`Local-Sandboxing-on-Windows.md` § 1.2 transparency, § 5.8 "File size
/// and times").
///
/// On the interpose transport (§ 5.8 map on) and the WinFsp transport,
/// `drive_alias_probe meta` makes the session's changes to a workspace
/// directory — truncates, extends, appends to and overwrites host files,
/// creates a file and closes it, creates one and keeps it open — then reads
/// the size, the allocation size and the four times of each object (and of
/// an untouched host file, a directory and a junction) through every route a
/// program takes: `FindFirstFileW`, `FindFirstFileExW` (`FindExInfoBasic`,
/// `FIND_FIRST_EX_LARGE_FETCH`), the narrow `FindFirstFileA`, each
/// `NtQueryDirectoryFile` class that carries them and
/// `NtQueryDirectoryFileEx`, `GetFileAttributesExW` and
/// `NtQueryFullAttributesFile`, and then an open (`FileBasicInfo`,
/// `FileStandardInfo`) — once before anything opened the objects and once
/// after. Required: every answer is the host's from an identical directory
/// treated the same way — sizes and allocation sizes exactly, times by
/// whether they agree with the open's ([`meta_cell_violations`]) — and so
/// are the failures of a find of a missing name (`ERROR_FILE_NOT_FOUND`,
/// and `STATUS_NO_SUCH_FILE` for the query that starts a scan) and of a
/// directory spelled with a trailing separator; and the host workspace is
/// untouched.
///
/// In the same session, `drive_alias_probe dots` lists directories of every
/// class — empty, holding entries (one named `!b.txt`, which sorts before
/// `.`), made by the session, removed through another open and listed
/// through an open made before, the workspace root and the drive's root —
/// in the workspace, a `--mount-rw` carve-out and a read-only directory
/// outside the workspace, through every finds and directory-query route, and
/// each answer must be the host's for identical directories on the same
/// volume ([`dots_violations`]): `.` and `..` first in every directory but a
/// root, `.` with what an open of the directory reports and `..` with what
/// an open of its parent reports on NTFS — the directory's own record with
/// file id 0 on ReFS (`agentharborfs_proto::dot_entries`). Until 2026-10-09
/// neither transport listed them but `FindFirstFileW` in the workspace, and
/// that with no times: a wildcard find of an empty directory outside the
/// workspace failed `ERROR_FILE_NOT_FOUND`, and every directory query lacked
/// them (agent-harbor-pm
/// `issues/2026-10-08-an-empty-directory-outside-the-workspace-lists-as-not-found.md`,
/// closed by that commit).
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_listings_report_what_an_open_reports() {
    const TEST: &str = "listings_report_what_an_open_reports";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let probe = PathBuf::from(env!("CARGO_BIN_EXE_drive_alias_probe"));
    assert!(
        probe.exists(),
        "drive_alias_probe not built at {} — see its [[bin]] in crates/ah-cli/Cargo.toml",
        probe.display()
    );
    // The host's answers, from an identical directory.
    let host_scratch = tempfile::tempdir().expect("host scratch");
    let host_dir = host_scratch.path().join("meta");
    meta_fixture_dir(&host_dir);
    let host = host_probe_report(&["meta".as_ref(), "HOST".as_ref(), host_dir.as_os_str()]);
    // The host's `.` and `..`, from directories made as the session's are:
    // the workspace's in `dots`, beside `meta` and a `.git` directory as in
    // the workspace root (`top`); a carve-out's and an outside directory's
    // shape is the workspace's.
    std::fs::create_dir(host_scratch.path().join(".git")).expect("host .git");
    let host_dots = host_scratch.path().join("dots");
    dots_fixture(&host_dots);
    let host_drive = drive_root_of(host_scratch.path());
    host_probe_report(&[
        "mkdir".as_ref(),
        "HDMK".as_ref(),
        host_dots.join("made").as_os_str(),
    ]);
    let host_dot_report = host_probe_report(
        &dots_probe_args(&host_dots, host_scratch.path(), &host_drive, None, None)
            .iter()
            .map(|a| a.as_ref())
            .collect::<Vec<&std::ffi::OsStr>>(),
    );
    let mut violations: Vec<String> = Vec::new();
    violations.extend(dots_host_sanity(&host_dot_report));
    let expected_keys = 2 * META_LABELS.len() * META_CLASSES.len();
    if host.len() < expected_keys {
        violations.push(format!(
            "(host) the probe reported {} keys, fewer than the {expected_keys} cells",
            host.len()
        ));
    }

    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        let workspace = fresh_git_workspace();
        let dir = workspace.path().join("meta");
        meta_fixture_dir(&dir);
        let ws_dots = workspace.path().join("dots");
        dots_fixture(&ws_dots);
        let carveout = tempfile::tempdir().expect("carve-out");
        dots_fixture(carveout.path());
        let outside = tempfile::tempdir().expect("outside directory");
        dots_fixture(outside.path());
        let seeded: Vec<(&str, u64)> = ["host.txt", "trunc.txt", "ext.txt", "app.txt", "over.txt"]
            .into_iter()
            .map(|n| {
                let len = std::fs::metadata(dir.join(n)).map_or(u64::MAX, |m| m.len());
                (n, len)
            })
            .collect();
        let dots_args = dots_probe_args(
            &ws_dots,
            workspace.path(),
            &drive_root_of(workspace.path()),
            Some(carveout.path()),
            Some(outside.path()),
        );
        let script = format!(
            "P={}; \"$P\" meta WS {}; \"$P\" mkdir DMK {}; \"$P\" {}; echo META_PROBE_DONE",
            bash_single_quote(&path_for_bash(&probe)),
            bash_single_quote(&dir.to_string_lossy()),
            bash_single_quote(&ws_dots.join("made").to_string_lossy()),
            dots_args.iter().map(|a| bash_single_quote(a)).collect::<Vec<_>>().join(" "),
        );
        let script_file = BashScript::new(&script);
        let mut cmd = ah_command(&ah);
        cmd.args(["sandbox", "--fs-snapshots", provider])
            .arg("--mount-rw")
            .arg(carveout.path())
            .arg("--")
            .args(script_file.argv(&bash))
            .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
            .current_dir(workspace.path());
        if let Some(net) = safety_net {
            cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
        }
        let output = bounded_command::output_bounded(cmd);
        let capture = write_sandbox_capture_log(
            &format!("{TEST}-{}", label.replace('/', "-")),
            &output.stdout,
            &output.stderr,
        );
        let sandboxed = drive_alias_results(&output.stdout);
        if !output.stdout.contains("META_PROBE_DONE") {
            violations.push(format!(
                "({label}) the probe script did not run to completion"
            ));
        }
        let mut lines = Vec::new();
        for (host_key, want) in &host {
            let name = format!("WS{}", host_key.trim_start_matches("HOST"));
            let got = sandboxed.get(&name).map(String::as_str).unwrap_or("<missing>");
            lines.push(format!("  {name}: host={want} sandbox={got}"));
            // A class's answer is judged with its object's open's.
            let open_key = host_key
                .rsplit_once('_')
                .filter(|(_, class)| META_CLASSES.contains(class))
                .map(|(prefix, _)| format!("{prefix}_HANDLE"));
            match open_key {
                Some(host_open) => {
                    let ws_open = format!("WS{}", host_open.trim_start_matches("HOST"));
                    let host_open = host.get(&host_open).map(String::as_str).unwrap_or("");
                    let ws_open = sandboxed.get(&ws_open).map(String::as_str).unwrap_or("");
                    // `HOST`, untouched, is first copied up by its own open
                    // in the first pass.
                    let copied_by_the_open = host_key.starts_with("HOST_HOST_");
                    violations.extend(
                        meta_cell_violations(
                            &name,
                            (want, host_open),
                            (got, ws_open),
                            copied_by_the_open,
                        )
                        .into_iter()
                        .map(|v| format!("({label}) {v}")),
                    );
                }
                None if got != want.as_str() => violations.push(format!(
                    "({label}) {name}: the sandbox reports `{got}`, the host `{want}`"
                )),
                None => {}
            }
        }
        // Isolation: the host workspace keeps its files as they were.
        for (name, len) in &seeded {
            let now = std::fs::metadata(dir.join(name)).map_or(u64::MAX, |m| m.len());
            if now != *len {
                violations.push(format!(
                    "({label}) the host workspace's {name} is {now} bytes after the session, was {len}"
                ));
            }
        }
        for name in ["closed.txt", "open.txt"] {
            if dir.join(name).exists() {
                violations.push(format!(
                    "({label}) the session's {name} reached the host workspace"
                ));
            }
        }
        // `.` and `..`, as the host lists them.
        let (dot_violations, dot_lines) = dots_violations(label, &host_dot_report, &sandboxed);
        violations.extend(dot_violations);
        lines.extend(dot_lines);
        if sandboxed.get("DMK").map(String::as_str) != Some("OK")
            || ws_dots.join("made").exists()
            || !ws_dots.join("gone").exists()
        {
            violations.push(format!(
                "({label}) the session's `dots` directories: made {:?}; the host workspace's \
                 made {}, gone {}",
                sandboxed.get("DMK"),
                ws_dots.join("made").exists(),
                ws_dots.join("gone").exists()
            ));
        }
        // The carve-out is the host: the directory the session removed is
        // gone from it.
        if carveout.path().join("gone").exists() {
            violations.push(format!(
                "({label}) the carve-out directory the session removed is still there"
            ));
        }
        contexts.push(format!(
            "[{label}] exit {:?}, capture: {}\n{}",
            output.status_code,
            capture.display(),
            lines.join("\n")
        ));
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}

/// What a host process sees of a directory: the names of its entries, and
/// its `LastWriteTime` and `ChangeTime` (`FILE_BASIC_INFO`,
/// <https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_basic_info>).
///
/// The times are read through a `FILE_READ_ATTRIBUTES` open, which moves
/// none of them; NTFS moves a directory's `LastWriteTime` and `ChangeTime`
/// whenever an entry is created in it or removed from it, so a sandbox that
/// makes and removes something in the host directory shows here even when
/// the listing afterwards is the same.
#[derive(Debug, PartialEq, Eq)]
struct HostDirRecord {
    entries: std::collections::BTreeSet<String>,
    last_write_time: i64,
    change_time: i64,
}

fn host_dir_record(dir: &std::path::Path) -> HostDirRecord {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileBasicInfo, GetFileInformationByHandleEx,
    };
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("list {}: {e}", dir.display()))
        .map(|e| e.expect("directory entry").file_name().to_string_lossy().into_owned())
        .collect();
    let handle = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .unwrap_or_else(|e| panic!("open {} for its attributes: {e}", dir.display()));
    // SAFETY: an all-zero FILE_BASIC_INFO is a valid value of the plain-data
    // struct, and the call writes at most `size_of::<FILE_BASIC_INFO>()`
    // bytes into it through a handle that stays open for the call.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle() as _,
            FileBasicInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    assert_ne!(
        ok,
        0,
        "GetFileInformationByHandleEx(FileBasicInfo) on {}: {}",
        dir.display(),
        std::io::Error::last_os_error()
    );
    HostDirRecord {
        entries,
        last_write_time: info.LastWriteTime,
        change_time: info.ChangeTime,
    }
}

/// **A session does not touch the host workspace: not its entries, not its
/// root directory's times — while it runs or after it ends**
/// (`Local-Sandboxing-on-Windows.md` § 1 "Isolate the branch from the host",
/// § 1.2 isolation, § 5.1 "The session's temporary directory").
///
/// On the interpose transport with the § 5.8 map on and off, and on the
/// WinFsp transport, two sessions run in a fresh workspace: one that does
/// nothing, and one that writes in the workspace root (a new file, an
/// appended host file, a new directory tree, a removed host file) and spools
/// a file into its `TMP` directory, as gcc does (`mktemp`). Each
/// then signals through a `--mount-rw` carve-out and waits there, so the
/// host's view of the workspace is read while the session is live, and
/// again once it has ended. Required: the root's entries, `LastWriteTime`
/// and `ChangeTime` are the ones it had before the session, at both reads;
/// and the session saw its own writes.
///
/// Until 2026-10-09 `ah sandbox` made the session's `TMP` directory,
/// `.ah-tmp-<pid>`, in the host workspace root before launching the child
/// and removed it afterwards: the entry was there for any host process to
/// see for the session's whole life, and every session moved the root's
/// `LastWriteTime` and `ChangeTime`.
#[test]
#[serial_test::parallel(env)]
fn e2e_windows_sandbox_session_leaves_the_host_workspace_root_untouched() {
    const TEST: &str = "session_leaves_the_host_workspace_root_untouched";
    let Some(control_path) = resolve_agentharborfs_control_path() else {
        skip(TEST, "AgentHarborFS WinFsp host not available");
        return;
    };
    let ah = ah_binary_path();
    let bash = resolve_test_bash();
    let mut violations: Vec<String> = Vec::new();
    let mut contexts: Vec<String> = Vec::new();
    for (label, provider, safety_net) in [
        ("interpose/net-on", "agentharborfs-interpose", Some("1")),
        ("interpose/net-off", "agentharborfs-interpose", Some("0")),
        ("winfsp", "agentharborfs-winfsp", None),
    ] {
        for (scenario, work) in [
            ("idle", ":"),
            (
                "writes",
                "echo made > new.txt && echo appended >> README.md && mkdir -p made/sub \
                 && echo deep > made/sub/f.txt && rm seeded.txt \
                 && t=\"$(mktemp)\" && echo spooled > \"$t\" && grep -q spooled \"$t\" \
                 && echo \"TMP_FILE=$t\"",
            ),
        ] {
            let context = format!("{label}/{scenario}");
            let workspace = fresh_git_workspace();
            let ws = workspace.path();
            std::fs::write(ws.join("README.md"), "host readme\n").expect("seed README.md");
            std::fs::write(ws.join("seeded.txt"), "host file\n").expect("seed seeded.txt");
            std::fs::create_dir(ws.join("dir")).expect("seed dir");
            let signals = tempfile::tempdir().expect("signal carve-out");
            let (ready, go) = (signals.path().join("ready"), signals.path().join("go"));
            let before = host_dir_record(ws);

            // The session does its work, says it is ready, and waits (at
            // most a minute) for the host to have looked; then shows what
            // it made, so a session that did nothing cannot pass.
            let script = format!(
                "{work} || echo WORK_FAILED; : > {ready}; i=0; \
                 while [ ! -e {go} ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done; \
                 [ -e {go} ] || echo GO_NEVER_CAME; ls -a; \
                 cat new.txt made/sub/f.txt 2>/dev/null; echo SESSION_DONE",
                ready = bash_single_quote(&path_for_bash(&ready)),
                go = bash_single_quote(&path_for_bash(&go)),
            );
            // Joined below, before this guard of the script file goes.
            let script_file = BashScript::new(&script);
            let mut cmd = ah_command(&ah);
            cmd.args(["sandbox", "--fs-snapshots", provider])
                .arg("--mount-rw")
                .arg(signals.path())
                .arg("--")
                .args(script_file.argv(&bash))
                .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
                .current_dir(ws);
            if let Some(net) = safety_net {
                cmd.env("AGENTHARBORFS_INTERPOSE_SAFETY_NET", net);
            }
            let session = std::thread::spawn(move || bounded_command::output_bounded(cmd));

            // Read the host's view while the session waits in its loop.
            let mut during = None;
            while !session.is_finished() {
                if ready.exists() {
                    during = Some(host_dir_record(ws));
                    std::fs::write(&go, "").expect("signal the session");
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let output = session.join().expect("session thread");
            let after = host_dir_record(ws);
            let capture = write_sandbox_capture_log(
                &format!("{TEST}-{}", context.replace('/', "-")),
                &output.stdout,
                &output.stderr,
            );

            if !output.stdout.contains("SESSION_DONE") || output.stdout.contains("GO_NEVER_CAME") {
                violations.push(format!(
                    "({context}) the session did not run to completion (exit {:?})",
                    output.status_code
                ));
            }
            if output.stdout.contains("WORK_FAILED") {
                violations.push(format!("({context}) the session's writes failed"));
            }
            if scenario == "writes"
                && !(output.stdout.contains("made\n")
                    && output.stdout.contains("deep")
                    && output.stdout.contains("TMP_FILE="))
            {
                violations.push(format!(
                    "({context}) the session does not see what it wrote in its branch"
                ));
            }
            match &during {
                None => violations.push(format!(
                    "({context}) the session never signalled that it was ready"
                )),
                Some(during) if *during != before => violations.push(format!(
                    "({context}) while the session ran, the host workspace root was \
                     {during:?}; before it, {before:?}"
                )),
                Some(_) => {}
            }
            if after != before {
                violations.push(format!(
                    "({context}) after the session, the host workspace root is \
                     {after:?}; before it, {before:?}"
                ));
            }
            contexts.push(format!(
                "[{context}] exit {:?}, capture: {}",
                output.status_code,
                capture.display()
            ));
        }
    }
    diag(&format!("[{TEST}]\n{}", contexts.join("\n")));
    assert!(
        violations.is_empty(),
        "{TEST}: {} violation(s):\n{}\n\n{}",
        violations.len(),
        violations.join("\n"),
        contexts.join("\n")
    );
}
