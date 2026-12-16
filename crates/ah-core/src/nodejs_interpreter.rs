// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Node.js interpreter selection and resolution for the TypeScript loop driver.
//!
//! This module provides the logic for locating and validating Node.js interpreters
//! when using the `agent-harbor` task executor. The TypeScript loop driver requires
//! a Node.js runtime, which can be provided by:
//!
//! 1. **Electron** - The GUI bundles Electron, which can run Node.js scripts via
//!    the `ELECTRON_RUN_AS_NODE=1` environment variable.
//! 2. **System node** - A Node.js installation in the system PATH.
//! 3. **Explicit path** - A user-specified path to a Node.js executable.
//!
//! # Fallback Chain
//!
//! In `Auto` mode the interpreter is the `node` on the system PATH, and with
//! none (or none adequate) the lookup fails with a message that names the fix
//! ([`auto_candidates`]). It never offers the installed GUI application's
//! Electron: the shipped app's `RunAsNode` fuse is off on every platform, so
//! Electron ignores `ELECTRON_RUN_AS_NODE` and probing it would start the GUI
//! (specs/Packaging.md PKG-AREQ11, amended 2026-12-16). Agent Harbor's own
//! `ah-node` takes this place from AHE-M3 (macOS) and AHE-M4 (Linux, Windows).
//!
//! A runtime that is found is used only if it is *adequate*: it can `require()`
//! an ES module (see [`probe_runtime`]). The ah-lib loop driver compiles to
//! CommonJS and loads the ESM-only `@agent-harbor/sdk`, `workflow-sdk` and
//! `milestones-file` packages with `require()`, which fails with
//! `ERR_REQUIRE_ESM` on an older runtime before any agent starts. An inadequate
//! runtime is skipped and the next one is tried.
//!
//! # Platform-Specific Electron Locations
//!
//! - **macOS**: `/Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor`
//! - **Windows**: `%PROGRAMFILES%\Agent Harbor\Agent Harbor.exe`
//! - **Linux**: `/usr/lib/agent-harbor/agent-harbor` or `~/.local/share/agent-harbor/agent-harbor`
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_core::nodejs_interpreter::{find_nodejs_interpreter, NodejsCommand};
//! use ah_domain_types::NodejsInterpreter;
//!
//! let interpreter = NodejsInterpreter::Auto;
//! match find_nodejs_interpreter(&interpreter) {
//!     Ok(cmd) => {
//!         println!("Using interpreter: {}", cmd.path.display());
//!         for (key, value) in &cmd.env_vars {
//!             println!("  {}={}", key, value);
//!         }
//!     }
//!     Err(e) => eprintln!("Failed to find interpreter: {}", e),
//! }
//! ```

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_domain_types::NodejsInterpreter;
use thiserror::Error;
use which::which;

// =============================================================================
// Error Types
// =============================================================================

/// Errors that can occur during Node.js interpreter resolution.
#[derive(Debug, Error)]
pub enum NodejsInterpreterError {
    /// No suitable Node.js interpreter could be found.
    #[error("No Node.js interpreter found. {message}")]
    NotFound { message: String },

    /// The specified interpreter path does not exist.
    #[error("The specified Node.js interpreter path does not exist: {path}")]
    PathNotExists { path: PathBuf },

    /// The specified interpreter path is not a file.
    #[error("The specified Node.js interpreter path is not a file: {path}")]
    PathNotFile { path: PathBuf },

    /// The specified interpreter path is not executable.
    #[error("The specified Node.js interpreter is not executable: {path}")]
    NotExecutable { path: PathBuf },

    /// Failed to determine the home directory.
    #[error("Failed to determine home directory")]
    NoHomeDirectory,

    /// An I/O error occurred while validating the interpreter.
    #[error("I/O error while validating interpreter: {0}")]
    Io(#[from] std::io::Error),

    /// The Electron automation host cannot start: the app, one of its
    /// libraries, or (on a host without a display) `sway` is missing
    /// (specs/Packaging.md § Package Hierarchy; BPP-M2p).
    #[error("{0}")]
    AutomationHost(crate::automation_host::AutomationHostProblem),
}

/// Result type for Node.js interpreter operations.
pub type Result<T> = std::result::Result<T, NodejsInterpreterError>;

// =============================================================================
// ElectronLaunchConfig (for GUI automation mode)
// =============================================================================

/// Configuration for launching Electron in automation mode.
///
/// In an installed environment, the Electron binary is the packaged Agent Harbor
/// app and needs no extra arguments. In a dev workspace, the Electron binary
/// comes from `node_modules/electron/dist/` and requires the app directory
/// (`electron-app/`) as a leading argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElectronLaunchConfig {
    /// Path to the Electron binary.
    pub binary_path: PathBuf,

    /// Arguments to insert before `--automation-mode`.
    ///
    /// In dev mode this contains the path to the `electron-app/` directory.
    /// In installed mode this is empty.
    pub pre_args: Vec<String>,
}

// =============================================================================
// NodejsCommand
// =============================================================================

/// A resolved Node.js command ready for execution.
///
/// This struct contains all the information needed to spawn a Node.js process:
/// - The path to the interpreter executable
/// - Any environment variables that need to be set (e.g., `ELECTRON_RUN_AS_NODE=1`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodejsCommand {
    /// Path to the Node.js interpreter executable.
    pub path: PathBuf,

    /// Environment variables to set when spawning the process.
    /// For Electron interpreters, this includes `ELECTRON_RUN_AS_NODE=1`.
    pub env_vars: Vec<(String, String)>,

    /// Whether this command uses Electron as the interpreter.
    /// This is useful for logging and debugging.
    pub is_electron: bool,
}

impl NodejsCommand {
    /// Create a new NodejsCommand for a standard Node.js interpreter.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            env_vars: Vec::new(),
            is_electron: false,
        }
    }

    /// Create a new NodejsCommand for an Electron interpreter.
    ///
    /// This automatically sets the `ELECTRON_RUN_AS_NODE=1` environment variable,
    /// which tells Electron to behave as a Node.js runtime instead of launching
    /// the GUI application.
    ///
    /// Reference: https://www.electronjs.org/docs/latest/api/environment-variables#electron_run_as_node
    pub fn from_electron(path: PathBuf) -> Self {
        Self {
            path,
            env_vars: vec![("ELECTRON_RUN_AS_NODE".to_string(), "1".to_string())],
            is_electron: true,
        }
    }

    /// Add an environment variable to the command.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_vars.push((key.into(), value.into()));
        self
    }
}

// =============================================================================
// Interpreter Resolution
// =============================================================================

/// Find and validate a Node.js interpreter based on the configuration.
///
/// This is the main entry point for interpreter resolution. It handles all three
/// interpreter modes:
///
/// - `Auto`: The system `node` on PATH, never the GUI app's Electron
///   ([`auto_candidates`]); a runtime that cannot load the loop driver
///   ([`probe_runtime`]) is skipped, and with none the error names the fix
/// - `Electron`: Locate the Electron binary from the GUI installation
/// - `Path`: Validate and use the specified path
///
/// # Arguments
///
/// * `interpreter` - The interpreter configuration to resolve
///
/// # Returns
///
/// A `NodejsCommand` containing the path and any required environment variables,
/// or an error if no suitable interpreter could be found.
///
/// # Example
///
/// ```rust,ignore
/// use ah_core::nodejs_interpreter::find_nodejs_interpreter;
/// use ah_domain_types::NodejsInterpreter;
///
/// let cmd = find_nodejs_interpreter(&NodejsInterpreter::Auto)?;
/// println!("Using: {}", cmd.path.display());
/// ```
pub fn find_nodejs_interpreter(interpreter: &NodejsInterpreter) -> Result<NodejsCommand> {
    match interpreter {
        NodejsInterpreter::Auto => find_auto_interpreter(),
        NodejsInterpreter::Electron => {
            let path = find_electron_binary()?;
            Ok(NodejsCommand::from_electron(path))
        }
        NodejsInterpreter::Path(path) => {
            validate_interpreter_path(path)?;
            // Check if the path points to an Electron binary
            if is_electron_binary(path) {
                Ok(NodejsCommand::from_electron(path.clone()))
            } else {
                Ok(NodejsCommand::new(path.clone()))
            }
        }
    }
}

/// [`find_nodejs_interpreter`] for async code: the lookup runs on Tokio's
/// blocking pool, never on the calling worker.
///
/// The `Auto` mode starts each runtime it finds to probe it
/// ([`probe_runtime`]). That takes tens of milliseconds, but a runtime that
/// hangs is waited for up to [`RUNTIME_PROBE_TIMEOUT`], and an async server
/// that called the blocking lookup directly would hold a runtime worker (and
/// every task queued on it) for that long.
///
/// Must be called inside a Tokio runtime.
pub async fn find_nodejs_interpreter_async(
    interpreter: &NodejsInterpreter,
) -> Result<NodejsCommand> {
    let interpreter = interpreter.clone();
    match tokio::task::spawn_blocking(move || find_nodejs_interpreter(&interpreter)).await {
        Ok(result) => result,
        // A panic in the lookup is the caller's panic, as it would be had the
        // lookup run on its own thread.
        Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
        Err(err) => Err(NodejsInterpreterError::Io(std::io::Error::other(format!(
            "the Node.js interpreter lookup did not complete: {err}"
        )))),
    }
}

/// Auto-detect the Node.js interpreter: the first adequate runtime of
/// [`auto_candidates`], or an error that names the fix
/// ([`auto_not_found_message`]).
fn find_auto_interpreter() -> Result<NodejsCommand> {
    let installed_electron = find_electron_binary().ok();
    let system_node = find_system_node().ok();
    select_adequate_runtime(auto_candidates(installed_electron, system_node)).map_err(|rejected| {
        NodejsInterpreterError::NotFound {
            message: auto_not_found_message(&rejected),
        }
    })
}

/// The runtimes `Auto` tries, in order: the system `node` on PATH, when there
/// is one.
///
/// The installed GUI application's Electron (`installed_electron`) is never
/// offered. Its `RunAsNode` fuse is off on every platform, so it ignores
/// `ELECTRON_RUN_AS_NODE`: probing it would start the GUI app (opening a
/// window) until the probe gave up, and it could never run the loop driver.
/// Until `ah-node` ships (AHE-M3 on macOS, AHE-M4 on Linux and Windows) the
/// loop driver runs on `node` on PATH everywhere (specs/Packaging.md
/// PKG-AREQ11, amended 2026-12-16). `--nodejs-interpreter electron` still
/// names the app's Electron explicitly.
fn auto_candidates(
    installed_electron: Option<PathBuf>,
    system_node: Option<PathBuf>,
) -> Vec<NodejsCommand> {
    if let Some(electron) = installed_electron {
        tracing::debug!(
            "Auto mode: not offering the installed app's Electron at {} (its RunAsNode fuse is off)",
            electron.display()
        );
    }
    system_node
        .map(|node| {
            tracing::debug!("Auto mode: found system node at {}", node.display());
            NodejsCommand::new(node)
        })
        .into_iter()
        .collect()
}

/// The error `Auto` reports when no adequate runtime was found: what to
/// install, and why each runtime it found was skipped.
fn auto_not_found_message(rejected: &[(NodejsCommand, String)]) -> String {
    format!(
        "The agent-harbor task executor requires Node.js to run the TypeScript loop driver, \
         and found no adequate `node` on PATH. Until Agent Harbor ships its own runtime \
         (ah-node), it runs on the node on PATH. Please either:\n\
         \n\
         1. Install Node.js 22.12 or newer (for example `brew install node` on macOS, or \
         from https://nodejs.org) and make sure `node` is on your PATH\n\
         2. Use --nodejs-interpreter <path> to name a Node.js executable explicitly\n\
         \n\
         {}",
        rejected_runtimes_help(rejected)
    )
}

/// The first of `candidates`, in order, that [`probe_runtime`] finds
/// adequate. Candidates after it are not probed.
///
/// On failure, returns every candidate with the reason it was rejected (empty
/// when there were no candidates at all), for the caller's error message.
fn select_adequate_runtime(
    candidates: Vec<NodejsCommand>,
) -> std::result::Result<NodejsCommand, Vec<(NodejsCommand, String)>> {
    let mut rejected = Vec::new();
    for candidate in candidates {
        match probe_runtime(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(reason) => {
                tracing::warn!(
                    "Skipping Node.js runtime {}: {reason}",
                    candidate.path.display()
                );
                rejected.push((candidate, reason));
            }
        }
    }
    Err(rejected)
}

/// The lines of the "no interpreter" error that say why each runtime found
/// was skipped; empty when none was found.
fn rejected_runtimes_help(rejected: &[(NodejsCommand, String)]) -> String {
    if rejected.is_empty() {
        return String::new();
    }
    let mut help = String::from(
        "Found, but cannot load the loop driver (it needs a runtime that can require() an \
         ES module: Node.js 20.19, 22.12, 23 or newer):\n",
    );
    for (candidate, reason) in rejected {
        help.push_str(&format!("  - {}: {reason}\n", candidate.path.display()));
    }
    help.push('\n');
    help
}

/// The script [`probe_runtime`] runs. It prints the runtime's version and
/// whether it can `require()` an ES module.
///
/// `process.features.require_module` is Node.js's own report of that
/// capability: true where `require(esm)` is enabled (unflagged from 20.19.0,
/// 22.12.0 and 23.0.0; behind `--experimental-require-module` in 22.10 and
/// 22.11, where it reflects the flag) and absent before it existed, as in the
/// Node.js 20.18 that Electron 33 embeds (the app's runtime until PKG-AREQ5
/// moved it to Electron 41, Node.js 24.18, which reports it; see
/// `specs/Packaging.md`).
/// <https://nodejs.org/api/process.html#processfeaturesrequire_module>
/// <https://nodejs.org/api/modules.html#loading-ecmascript-modules-using-require>
const REQUIRE_ESM_PROBE: &str =
    "process.stdout.write(process.version + ' ' + (process.features.require_module === true))";

/// How long [`probe_runtime`] waits for the runtime to answer. Generous,
/// because the first start of a freshly installed app can be slowed by the
/// platform's code-signature checks.
const RUNTIME_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// The most of the capability probe's output [`probe_runtime`] reads. The
/// answer ([`REQUIRE_ESM_PROBE`]) is a version and a boolean.
const PROBE_OUTPUT_LIMIT: u64 = 4096;

/// Check that `runtime` can run the loop driver: it starts, and it can
/// `require()` an ES module ([`REQUIRE_ESM_PROBE`]).
///
/// The probe runs the runtime in the environment the loop driver will inherit:
/// the command's environment variables (`ELECTRON_RUN_AS_NODE=1` for
/// Electron) over the inherited environment, so an inherited `NODE_OPTIONS`
/// such as `--experimental-require-module` counts for the probe as it will for
/// the real run. (Per-task variables the executor adds later are not known
/// here and are not applied.) An Electron whose `RunAsNode` fuse is off fails the probe
/// too, because it does not run the script.
///
/// Returns why the runtime is not adequate.
fn probe_runtime(runtime: &NodejsCommand) -> std::result::Result<(), String> {
    probe_runtime_within(runtime, RUNTIME_PROBE_TIMEOUT)
}

/// [`probe_runtime`] with a deadline of `timeout` for the runtime's answer.
fn probe_runtime_within(
    runtime: &NodejsCommand,
    timeout: Duration,
) -> std::result::Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};

    // The answer goes to an anonymous temporary file, not a pipe. A pipe
    // reaches end-of-file only when every process holding its write end has
    // closed it, not when the runtime exits: a process the runtime started
    // that inherited its stdout (a launcher stub's helper, say) would hold the
    // read open for as long as it lives, and a reader thread bounded by the
    // deadline would still be left behind, blocked, for that long. A file is
    // complete when the runtime exits, whoever else still holds it, and needs
    // no thread. The file is unlinked from the start (on Windows, deleted
    // when its last handle closes), so nothing is left behind either way.
    let mut output = tempfile::tempfile()
        .map_err(|err| format!("capability probe output file could not be created: {err}"))?;
    let child_stdout = output
        .try_clone()
        .map_err(|err| format!("capability probe output file could not be shared: {err}"))?;

    let mut command = Command::new(&runtime.path);
    command
        .arg("-e")
        .arg(REQUIRE_ESM_PROBE)
        .stdin(Stdio::null())
        .stdout(Stdio::from(child_stdout))
        .stderr(Stdio::null());
    for (key, value) in &runtime.env_vars {
        command.env(key, value);
    }
    let deadline = Instant::now() + timeout;
    let mut child = command.spawn().map_err(|err| format!("could not be started: {err}"))?;
    // `command` keeps the parent's copy of the child's stdout handle open
    // until it is dropped; nothing below needs it.
    drop(command);

    // Poll rather than block, so a runtime that hangs (a GUI that ignored
    // ELECTRON_RUN_AS_NODE, say) cannot stall the caller. On every early
    // return the runtime is killed and reaped.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "did not answer the capability probe within {}s",
                    timeout.as_secs_f32()
                ));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not be waited for: {err}"));
            }
        }
    };

    // The answer is a few bytes. Read at most a little more than that, so a
    // process the runtime left behind that keeps writing cannot make this
    // read large.
    let mut answer = Vec::new();
    output
        .seek(SeekFrom::Start(0))
        .and_then(|_| (&mut output).take(PROBE_OUTPUT_LIMIT).read_to_end(&mut answer))
        .map_err(|err| format!("capability probe output could not be read: {err}"))?;
    if !status.success() {
        return Err(format!("capability probe failed ({status})"));
    }
    let stdout = String::from_utf8_lossy(&answer);
    match stdout.trim().split_once(' ') {
        Some((_, "true")) => Ok(()),
        Some((version, "false")) => Err(format!("Node.js {version} cannot require() an ES module")),
        _ => Err(format!(
            "capability probe printed {:?}, not a version and true/false",
            stdout.trim()
        )),
    }
}

// =============================================================================
// Electron Binary Location
// =============================================================================

/// The Electron app's product name: `productName` in
/// `electron-app/electron-builder.yml`.
///
/// electron-builder names the installed app after it on macOS and Windows, so
/// the installed Electron binary is found by this name alone:
///
/// - macOS: the bundle is `<name>.app` and its `CFBundleExecutable` is
///   `Contents/MacOS/<name>`;
/// - Windows: the MSI installs into a directory called `<name>` (under
///   Program Files for a per-machine install, under `%LOCALAPPDATA%\Programs`
///   for a per-user one), and the executable is `<name>.exe`.
///
/// Both hold only while the builder config sets no `executableName` (which
/// would rename the binaries) or `menuCategory` (which would add a directory
/// level), while the `msi` section sets `oneClick: false` or
/// `perMachine: true`, and while the name stays within the characters the
/// Windows target accepts as a directory name (without both of the last two,
/// the installer uses `package.json`'s `name` as the directory). A test reads the builder config and checks all of this, so the two
/// cannot drift apart again; `nix/macos-app.nix` checks the same line.
///
/// - https://www.electron.build/configuration#productName
/// - https://www.electron.build/configuration#executableName
/// - https://www.electron.build/msi
///
/// `AgentHarbor.app` (no space) is not this app: it is the native Swift host
/// of the FSKit extension (`apps/macos/AgentHarbor`), whose executable cannot
/// run Node.js, so it must never be a candidate.
pub const ELECTRON_APP_PRODUCT_NAME: &str = "Agent Harbor";

/// The Electron binary of an app bundle installed in `applications_dir`
/// (`/Applications`, `~/Applications`, or any directory a test lays out).
pub fn macos_installed_electron_binary(applications_dir: &Path) -> PathBuf {
    applications_dir
        .join(format!("{ELECTRON_APP_PRODUCT_NAME}.app"))
        .join("Contents")
        .join("MacOS")
        .join(ELECTRON_APP_PRODUCT_NAME)
}

/// The Electron binary of an app installed by the MSI into
/// `programs_dir` (Program Files, `%LOCALAPPDATA%\Programs`, or any directory
/// a test lays out).
pub fn windows_installed_electron_binary(programs_dir: &Path) -> PathBuf {
    programs_dir
        .join(ELECTRON_APP_PRODUCT_NAME)
        .join(format!("{ELECTRON_APP_PRODUCT_NAME}.exe"))
}

/// Platform-specific paths where the Electron binary is expected to be found.
///
/// These paths correspond to the standard installation locations for the
/// Agent Harbor GUI application on each platform.
#[cfg(target_os = "macos")]
fn electron_binary_candidates() -> Vec<PathBuf> {
    let mut applications_dirs = vec![
        // Standard macOS application bundle location
        PathBuf::from("/Applications"),
    ];
    // User-specific application installation
    if let Some(home) = dirs::home_dir() {
        applications_dirs.push(home.join("Applications"));
    }
    applications_dirs
        .iter()
        .map(|dir| macos_installed_electron_binary(dir))
        .collect()
}

#[cfg(target_os = "windows")]
fn electron_binary_candidates() -> Vec<PathBuf> {
    let mut programs_dirs = Vec::new();

    // Per-machine install (the MSI's when the user picks "everyone" or runs
    // it with `ALLUSERS=1`, and the NSIS installer of earlier releases). A 64-bit
    // `ah.exe` sees the 64-bit Program Files here, which is where the x64 and
    // arm64 installers put the app.
    if let Ok(program_files) = std::env::var("PROGRAMFILES") {
        programs_dirs.push(PathBuf::from(program_files));
    }

    // Per-user install (the MSI's default scope)
    if let Some(local_app_data) = dirs::data_local_dir() {
        programs_dirs.push(local_app_data.join("Programs"));
    }

    programs_dirs.iter().map(|dir| windows_installed_electron_binary(dir)).collect()
}

#[cfg(target_os = "linux")]
fn electron_binary_candidates() -> Vec<PathBuf> {
    // Package install: the Electron app ships inside the activated runtime
    // payload, reached via the activation store's stable `current` pointer (see
    // packaging/nfpm/agent-harbor.yaml + agent-harbor-launcher). This is the path
    // the .desktop entry launches and the one real installs expose. Honor
    // AH_ACTIVATION_STORE the same way the launcher does (default /var/lib/agent-harbor).
    let activation_store = std::env::var("AH_ACTIVATION_STORE")
        .unwrap_or_else(|_| "/var/lib/agent-harbor".to_string());
    let mut candidates = vec![
        PathBuf::from(&activation_store).join("current/opt/agent-harbor/electron/agent-harbor-gui"),
        // Legacy/alternative system locations (kept as fallbacks)
        PathBuf::from("/usr/lib/agent-harbor/agent-harbor"),
        PathBuf::from("/usr/share/agent-harbor/agent-harbor"),
        PathBuf::from("/opt/agent-harbor/agent-harbor"),
    ];

    // User-local installation
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".local/share/agent-harbor/agent-harbor"));
        candidates.push(home.join(".local/lib/agent-harbor/agent-harbor"));
    }

    // Flatpak installation
    candidates.push(PathBuf::from(
        "/var/lib/flatpak/app/com.blocksense.AgentHarbor/current/active/files/bin/agent-harbor",
    ));

    // Snap installation
    candidates.push(PathBuf::from("/snap/agent-harbor/current/agent-harbor"));

    candidates
}

// Fallback for other platforms (e.g., FreeBSD)
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn electron_binary_candidates() -> Vec<PathBuf> {
    vec![]
}

/// Find the Electron binary from the GUI installation.
///
/// Searches platform-specific locations for the Agent Harbor GUI application's
/// Electron binary. The Electron binary can be used as a Node.js runtime by
/// setting the `ELECTRON_RUN_AS_NODE=1` environment variable.
///
/// # Returns
///
/// The path to the Electron binary, or an error if not found.
///
/// # Platform-Specific Locations
///
/// - **macOS**: `/Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor`
///   or the same under `~/Applications`
/// - **Windows**: `%PROGRAMFILES%\Agent Harbor\Agent Harbor.exe` or the same
///   under `%LOCALAPPDATA%\Programs`
/// - **Linux**: `/usr/lib/agent-harbor/agent-harbor` or `~/.local/share/agent-harbor/agent-harbor`
pub fn find_electron_binary() -> Result<PathBuf> {
    find_electron_binary_in(&electron_binary_candidates())
}

/// The first of `candidates` that is an executable file, or `NotFound`
/// listing all of them.
///
/// [`find_electron_binary`] passes the platform's install locations; tests
/// pass locations under a temporary directory.
pub fn find_electron_binary_in(candidates: &[PathBuf]) -> Result<PathBuf> {
    for candidate in candidates {
        let candidate = candidate.clone();
        // Skip empty paths (from failed home_dir lookups)
        if candidate.as_os_str().is_empty() {
            continue;
        }

        if candidate.exists() && candidate.is_file() {
            // On Unix, also check if executable
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(metadata) = candidate.metadata() {
                    let permissions = metadata.permissions();
                    if permissions.mode() & 0o111 != 0 {
                        tracing::debug!("Found Electron binary at: {}", candidate.display());
                        return Ok(candidate);
                    }
                }
            }

            // On Windows, .exe files are executable by default
            #[cfg(windows)]
            {
                tracing::debug!("Found Electron binary at: {}", candidate.display());
                return Ok(candidate);
            }

            // On other platforms, just check existence
            #[cfg(not(any(unix, windows)))]
            {
                tracing::debug!("Found Electron binary at: {}", candidate.display());
                return Ok(candidate);
            }
        }
    }

    Err(NodejsInterpreterError::NotFound {
        message: format!(
            "Could not find Electron binary. Expected locations:\n{}",
            electron_paths_help(candidates)
        ),
    })
}

/// Generate help text listing expected Electron binary paths for the current platform.
fn expected_electron_paths_help() -> String {
    electron_paths_help(&electron_binary_candidates())
}

/// Help text listing `candidates`, one per line.
fn electron_paths_help(candidates: &[PathBuf]) -> String {
    candidates
        .iter()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| format!("  - {}", p.display()))
        .collect::<Vec<_>>()
        .join("\n")
}

// =============================================================================
// Electron for Automation Mode
// =============================================================================

/// Find the Electron binary for GUI automation mode.
///
/// This is the main entry point for the `ah ask`, `ah research`, and
/// `ah agent ask-expert` commands that need to spawn Electron with
/// `--automation-mode`.
///
/// Binary resolution and app directory detection are independent concerns:
///
/// **Binary resolution** (first match wins):
/// 1. `AH_ELECTRON_PATH` environment variable (e.g., nix-managed electron on NixOS)
/// 2. Dev workspace `node_modules/electron/dist/` binary
/// 3. Installed Agent Harbor app at platform-specific locations
///
/// **App directory detection** (for dev mode):
/// Walks up from the current executable and CWD looking for an `electron-app/`
/// directory with a built `dist-electron/index.js`. When found, the app dir is
/// passed as a leading argument so the bare Electron binary knows where the app
/// entry point is. When not found (installed mode), no extra args are needed
/// because the installed binary is self-contained.
pub fn find_electron_for_automation() -> Result<ElectronLaunchConfig> {
    // Step 1: Detect dev app directory (independent of binary source)
    let dev_app_dir = find_dev_app_dir();

    // Step 2: Resolve the electron binary
    let binary_path = resolve_electron_binary(&dev_app_dir)?;

    // Step 3: Build pre_args from app dir if in dev mode
    let pre_args = match dev_app_dir {
        Some(app_dir) => vec![app_dir.to_string_lossy().into_owned()],
        None => vec![],
    };

    if pre_args.is_empty() && is_bare_electron_binary(&binary_path) {
        return Err(NodejsInterpreterError::NotFound {
            message: format!(
                "Resolved bare Electron binary at {}, but no built Agent Harbor Electron app was \
                 found. Browser automation needs either the Agent Harbor app of the installed \
                 agent-harbor package or a development checkout with \
                 electron-app/dist-electron/index.js. Run the Electron app build before using \
                 browser automation from a checkout.",
                binary_path.display()
            ),
        });
    }

    // The loader pre-check (BPP-M2p): the Electron runtime libraries are
    // dependencies of the agent-harbor package, so name the one that is
    // missing instead of letting Electron die at exec with a loader error.
    let missing = crate::automation_host::missing_libraries(&binary_path);
    if !missing.is_empty() {
        return Err(NodejsInterpreterError::AutomationHost(
            crate::automation_host::AutomationHostProblem::LibrariesMissing {
                binary: binary_path,
                sonames: missing,
            },
        ));
    }

    tracing::debug!(
        binary = %binary_path.display(),
        dev_app_dir = ?pre_args.first(),
        "Resolved Electron for automation mode"
    );

    Ok(ElectronLaunchConfig {
        binary_path,
        pre_args,
    })
}

/// Resolve the Electron binary path.
///
/// Search order:
/// 1. `AH_ELECTRON_PATH` env var (explicit override, e.g., nix devshell)
/// 2. Dev workspace `node_modules/electron/dist/` binary
/// 3. Installed Agent Harbor app binary
fn resolve_electron_binary(dev_app_dir: &Option<PathBuf>) -> Result<PathBuf> {
    // 1. Env var override (e.g., nix devshell sets this to a nix-managed electron)
    if let Ok(path_str) = std::env::var("AH_ELECTRON_PATH") {
        if !path_str.is_empty() {
            let path = PathBuf::from(&path_str);
            if path.exists() {
                tracing::debug!("Using AH_ELECTRON_PATH override: {}", path.display());
                return Ok(path);
            }
            tracing::warn!(
                "AH_ELECTRON_PATH is set to '{}' but the file does not exist, ignoring",
                path_str
            );
        }
    }

    // 2. Dev workspace node_modules binary
    if let Some(path) = find_dev_electron_binary() {
        return Ok(path);
    }

    // 3. Installed binary
    if let Ok(path) = find_electron_binary() {
        return Ok(path);
    }

    // Name the package the app belongs to, then where it was looked for
    // (BPP-M2p; specs/Packaging.md § Package Hierarchy).
    let dev_hint = if dev_app_dir.is_some() {
        "  Found electron-app/ but no usable Electron binary: on NixOS set \
         AH_ELECTRON_PATH in the nix devshell, otherwise run `yarn install` to get \
         node_modules/electron.\n"
    } else {
        ""
    };
    Err(NodejsInterpreterError::AutomationHost(
        crate::automation_host::AutomationHostProblem::AppMissing {
            searched: format!("{dev_hint}{}", expected_electron_paths_help()),
        },
    ))
}

/// Find the dev `electron-app/` directory by walking up from exe and CWD.
///
/// Returns the path to the `electron-app/` directory if it exists and is built
/// (i.e., contains `dist-electron/index.js`).
fn find_dev_app_dir() -> Option<PathBuf> {
    // Prefer CWD so an unbuilt checkout cannot accidentally borrow a built
    // app directory from the current executable's checkout.
    if let Ok(cwd) = std::env::current_dir() {
        match find_app_dir_from(cwd.as_path()) {
            AppDirSearch::Found(dir) => return Some(dir),
            AppDirSearch::Unbuilt => return None,
            AppDirSearch::Missing => {}
        }
    }

    // Try walking up from the current executable (works for `cargo run`).
    if let Ok(exe) = std::env::current_exe() {
        if let AppDirSearch::Found(dir) = find_app_dir_from(&exe) {
            return Some(dir);
        }
    }

    None
}

enum AppDirSearch {
    Found(PathBuf),
    Unbuilt,
    Missing,
}

/// Walk up from a starting path looking for an electron-app/ directory.
fn find_app_dir_from(start: &Path) -> AppDirSearch {
    let mut dir = if start.is_dir() {
        start
    } else {
        let Some(parent) = start.parent() else {
            return AppDirSearch::Missing;
        };
        parent
    };

    for _ in 0..6 {
        match check_dir_for_app(dir) {
            AppDirSearch::Missing => {}
            result => return result,
        }
        let Some(parent) = dir.parent() else {
            return AppDirSearch::Missing;
        };
        dir = parent;
    }
    AppDirSearch::Missing
}

/// Check if a directory contains a built electron-app/.
fn check_dir_for_app(dir: &Path) -> AppDirSearch {
    let electron_app_dir = dir.join("electron-app");
    if !electron_app_dir.is_dir() {
        return AppDirSearch::Missing;
    }

    let app_entry = electron_app_dir.join("dist-electron").join("index.js");
    if !app_entry.exists() {
        tracing::debug!(
            "Found electron-app/ at {} but dist-electron/index.js is missing. \
             Run: cd electron-app && npm run build:dev",
            electron_app_dir.display()
        );
        return AppDirSearch::Unbuilt;
    }

    AppDirSearch::Found(electron_app_dir)
}

/// Find the Electron binary from node_modules in a dev workspace.
fn find_dev_electron_binary() -> Option<PathBuf> {
    // Try walking up from the current executable
    if let Ok(exe) = std::env::current_exe() {
        if let Some(path) = walk_up_for_electron_binary(&exe) {
            return Some(path);
        }
    }

    // Also try from CWD
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(path) = check_dir_for_electron_binary(&cwd) {
            return Some(path);
        }
        if let Some(path) = walk_up_for_electron_binary(cwd.as_path()) {
            return Some(path);
        }
    }

    None
}

/// Walk up from a starting path looking for node_modules/electron/dist/.
fn walk_up_for_electron_binary(start: &Path) -> Option<PathBuf> {
    let mut dir = start.parent()?;
    for _ in 0..6 {
        if let Some(path) = check_dir_for_electron_binary(dir) {
            return Some(path);
        }
        dir = dir.parent()?;
    }
    None
}

/// Check if a directory has a node_modules/electron/dist/ binary.
fn check_dir_for_electron_binary(dir: &Path) -> Option<PathBuf> {
    let binary = dev_electron_binary_path(dir)?;
    if binary.exists() {
        return Some(binary);
    }
    // Also check under electron-app's own node_modules
    let binary = dev_electron_binary_path(&dir.join("electron-app"))?;
    if binary.exists() {
        return Some(binary);
    }
    None
}

/// Return the platform-specific path to the Electron binary within node_modules.
#[cfg(target_os = "linux")]
fn dev_electron_binary_path(workspace_root: &Path) -> Option<PathBuf> {
    Some(
        workspace_root
            .join("node_modules")
            .join("electron")
            .join("dist")
            .join("electron"),
    )
}

#[cfg(target_os = "macos")]
fn dev_electron_binary_path(workspace_root: &Path) -> Option<PathBuf> {
    Some(
        workspace_root
            .join("node_modules")
            .join("electron")
            .join("dist")
            .join("Electron.app")
            .join("Contents")
            .join("MacOS")
            .join("Electron"),
    )
}

#[cfg(target_os = "windows")]
fn dev_electron_binary_path(workspace_root: &Path) -> Option<PathBuf> {
    Some(
        workspace_root
            .join("node_modules")
            .join("electron")
            .join("dist")
            .join("electron.exe"),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn dev_electron_binary_path(_workspace_root: &Path) -> Option<PathBuf> {
    None
}

// =============================================================================
// System Node Detection
// =============================================================================

/// Find the system Node.js binary in PATH.
///
/// Uses the `which` crate to locate the `node` executable in the system PATH.
///
/// # Returns
///
/// The path to the `node` binary, or an error if not found.
pub fn find_system_node() -> Result<PathBuf> {
    which("node").map_err(|_| NodejsInterpreterError::NotFound {
        message: "Could not find 'node' in PATH. Please install Node.js or use a different \
                  interpreter option."
            .to_string(),
    })
}

// =============================================================================
// Path Validation
// =============================================================================

/// Validate that an explicit interpreter path exists and is executable.
///
/// Performs the following checks:
/// 1. The path exists
/// 2. The path is a file (not a directory)
/// 3. The file is executable (on Unix systems)
///
/// # Arguments
///
/// * `path` - The path to validate
///
/// # Returns
///
/// `Ok(())` if the path is valid, or an error describing the problem.
pub fn validate_interpreter_path(path: &Path) -> Result<()> {
    if !path.exists() {
        return Err(NodejsInterpreterError::PathNotExists {
            path: path.to_path_buf(),
        });
    }

    if !path.is_file() {
        return Err(NodejsInterpreterError::PathNotFile {
            path: path.to_path_buf(),
        });
    }

    // On Unix, check if the file is executable
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = path.metadata()?;
        let permissions = metadata.permissions();
        if permissions.mode() & 0o111 == 0 {
            return Err(NodejsInterpreterError::NotExecutable {
                path: path.to_path_buf(),
            });
        }
    }

    Ok(())
}

/// Check if a path appears to be an Electron binary.
///
/// This heuristic checks the binary name and known app-bundle layout, rather
/// than arbitrary parent directories. Repository checkouts and temp dirs may be
/// named after the product and must not turn a plain executable into Electron.
fn is_electron_binary(path: &Path) -> bool {
    // Check the filename
    if let Some(filename) = path.file_name().and_then(|n| n.to_str()) {
        let filename_lower = filename.to_lowercase();
        if filename_lower.contains("electron")
            || filename_lower.contains(&ELECTRON_APP_PRODUCT_NAME.to_lowercase())
            || filename_lower.contains("agentharbor")
            || filename_lower.contains("agent-harbor")
        {
            return true;
        }
    }

    // Check for macOS app bundle binary layout.
    let path_str = path.to_string_lossy().replace('\\', "/").to_lowercase();
    path_str.contains(".app/contents/macos/")
}

fn is_bare_electron_binary(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| {
            let name = name.to_ascii_lowercase();
            name == "electron" || name == "electron.exe"
        })
        .unwrap_or(false)
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::sync::{Mutex, OnceLock};
    use tempfile::TempDir;

    fn electron_resolution_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
    }

    struct EnvCwdGuard {
        cwd: PathBuf,
        ah_electron_path: Option<std::ffi::OsString>,
    }

    impl EnvCwdGuard {
        fn capture() -> Self {
            Self {
                cwd: std::env::current_dir().unwrap(),
                ah_electron_path: std::env::var_os("AH_ELECTRON_PATH"),
            }
        }
    }

    impl Drop for EnvCwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.cwd);
            match &self.ah_electron_path {
                Some(value) => std::env::set_var("AH_ELECTRON_PATH", value),
                None => std::env::remove_var("AH_ELECTRON_PATH"),
            }
        }
    }

    fn create_executable(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        File::create(path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    /// Test that NodejsCommand::new creates a command without env vars.
    #[test]
    #[serial_test::parallel(env)]
    fn test_nodejs_command_new() {
        let path = PathBuf::from("/usr/bin/node");
        let cmd = NodejsCommand::new(path.clone());

        assert_eq!(cmd.path, path);
        assert!(cmd.env_vars.is_empty());
        assert!(!cmd.is_electron);
    }

    /// Test that NodejsCommand::from_electron creates a command with ELECTRON_RUN_AS_NODE.
    #[test]
    #[serial_test::parallel(env)]
    fn test_nodejs_command_from_electron() {
        let path = PathBuf::from("/Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor");
        let cmd = NodejsCommand::from_electron(path.clone());

        assert_eq!(cmd.path, path);
        assert!(cmd.is_electron);
        assert_eq!(cmd.env_vars.len(), 1);
        assert_eq!(cmd.env_vars[0].0, "ELECTRON_RUN_AS_NODE");
        assert_eq!(cmd.env_vars[0].1, "1");
    }

    /// Test that with_env adds environment variables.
    #[test]
    #[serial_test::parallel(env)]
    fn test_nodejs_command_with_env() {
        let path = PathBuf::from("/usr/bin/node");
        let cmd = NodejsCommand::new(path)
            .with_env("NODE_ENV", "production")
            .with_env("DEBUG", "true");

        assert_eq!(cmd.env_vars.len(), 2);
        assert!(cmd.env_vars.contains(&("NODE_ENV".to_string(), "production".to_string())));
        assert!(cmd.env_vars.contains(&("DEBUG".to_string(), "true".to_string())));
    }

    /// Test that find_system_node works if node is in PATH.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_system_node() {
        // This test only passes if node is installed - it's informational
        match find_system_node() {
            Ok(path) => {
                assert!(path.exists(), "Found node should exist");
                assert!(
                    path.file_name().map(|n| n.to_string_lossy().contains("node")).unwrap_or(false),
                    "Path should contain 'node'"
                );
            }
            Err(_) => {
                // Node not installed - skip this test
            }
        }
    }

    /// Test Electron binary path construction for the current platform.
    #[test]
    #[serial_test::parallel(env)]
    fn test_electron_binary_paths() {
        let candidates = electron_binary_candidates();

        // Should have at least one candidate on any supported platform
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        assert!(
            !candidates.is_empty(),
            "Should have electron binary candidates"
        );

        // Verify paths are absolute and well-formed
        for candidate in &candidates {
            if candidate.as_os_str().is_empty() {
                continue; // Skip empty paths from failed home_dir lookups
            }
            assert!(
                candidate.is_absolute(),
                "Candidate path should be absolute: {}",
                candidate.display()
            );
        }

        // Platform-specific checks
        #[cfg(target_os = "macos")]
        {
            let mut expected = vec![PathBuf::from(
                "/Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor",
            )];
            if let Some(home) = dirs::home_dir() {
                expected
                    .push(home.join("Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor"));
            }
            assert_eq!(candidates, expected);
        }

        #[cfg(target_os = "windows")]
        {
            if let Ok(program_files) = std::env::var("PROGRAMFILES") {
                assert_eq!(
                    candidates.first(),
                    Some(&PathBuf::from(program_files).join("Agent Harbor\\Agent Harbor.exe"))
                );
            }
            if let Some(local_app_data) = dirs::data_local_dir() {
                assert_eq!(
                    candidates.last(),
                    Some(&local_app_data.join("Programs\\Agent Harbor\\Agent Harbor.exe"))
                );
            }
        }

        #[cfg(target_os = "linux")]
        {
            assert!(
                candidates.iter().any(|p| {
                    p.to_string_lossy().contains("/usr/lib/agent-harbor/agent-harbor")
                })
            );
        }
    }

    /// Test that validate_interpreter_path_exists passes for an existing file.
    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_interpreter_path_exists() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("test_node");

        // Create a file
        File::create(&test_file).unwrap();

        // Make it executable on Unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&test_file).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&test_file, perms).unwrap();
        }

        assert!(validate_interpreter_path(&test_file).is_ok());
    }

    /// Test that validate_interpreter_path fails for non-existent path.
    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_interpreter_path_not_exists() {
        let path = PathBuf::from("/nonexistent/path/to/node");
        let result = validate_interpreter_path(&path);

        assert!(result.is_err());
        match result.unwrap_err() {
            NodejsInterpreterError::PathNotExists { path: p } => {
                assert_eq!(p, path);
            }
            e => panic!("Expected PathNotExists error, got: {:?}", e),
        }
    }

    /// Test that validate_interpreter_path fails for a directory.
    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_interpreter_path_is_directory() {
        let temp_dir = TempDir::new().unwrap();
        let result = validate_interpreter_path(temp_dir.path());

        assert!(result.is_err());
        match result.unwrap_err() {
            NodejsInterpreterError::PathNotFile { .. } => {}
            e => panic!("Expected PathNotFile error, got: {:?}", e),
        }
    }

    /// Test that validate_interpreter_path fails for non-executable file on Unix.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_interpreter_path_not_executable() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("not_executable");

        // Create a non-executable file
        File::create(&test_file).unwrap();
        let mut perms = fs::metadata(&test_file).unwrap().permissions();
        perms.set_mode(0o644); // rw-r--r-- (not executable)
        fs::set_permissions(&test_file, perms).unwrap();

        let result = validate_interpreter_path(&test_file);
        assert!(result.is_err());
        match result.unwrap_err() {
            NodejsInterpreterError::NotExecutable { .. } => {}
            e => panic!("Expected NotExecutable error, got: {:?}", e),
        }
    }

    /// Test is_electron_binary detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_is_electron_binary() {
        // macOS Electron paths
        assert!(is_electron_binary(Path::new(
            "/Applications/AgentHarbor.app/Contents/MacOS/AgentHarbor"
        )));
        assert!(is_electron_binary(Path::new(
            "/Applications/Electron.app/Contents/MacOS/Electron"
        )));

        // Linux Electron paths
        assert!(is_electron_binary(Path::new(
            "/usr/lib/agent-harbor/agent-harbor"
        )));
        assert!(is_electron_binary(Path::new(
            "/home/user/.local/share/agent-harbor/agent-harbor"
        )));

        // Windows Electron paths: the installed app (#686), and the older name
        assert!(is_electron_binary(Path::new(
            "C:\\Program Files\\Agent Harbor\\Agent Harbor.exe"
        )));
        assert!(is_electron_binary(Path::new(
            "C:\\Program Files\\AgentHarbor\\AgentHarbor.exe"
        )));

        // Standard node paths should not be detected as Electron
        assert!(!is_electron_binary(Path::new("/usr/bin/node")));
        assert!(!is_electron_binary(Path::new("/usr/local/bin/node")));
        assert!(!is_electron_binary(Path::new(
            "/home/user/src/agent-harbor/.tmp/my_node"
        )));
        assert!(!is_electron_binary(Path::new(
            "C:\\Program Files\\nodejs\\node.exe"
        )));
    }

    /// The installed-app lookup (#686) and the builder config it follows.
    ///
    /// The lookup is tested on fake installs under temporary directories,
    /// never against the host's `/Applications` or Program Files (which may
    /// hold a real install). Each layout is spelled out literally here rather
    /// than built with the functions under test, so a wrong name in them fails.
    mod installed_app {
        use super::*;

        fn builder_config_text() -> String {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../electron-app/electron-builder.yml");
            fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
        }

        fn builder_config_lines() -> Vec<String> {
            builder_config_text().lines().map(|line| line.trim().to_string()).collect()
        }

        /// The trimmed lines of the builder config's top-level `name:`
        /// section: from its key to the next unindented, non-comment line.
        fn builder_config_section(name: &str) -> Vec<String> {
            let text = builder_config_text();
            let key = format!("{name}:");
            let mut lines = text.lines();
            assert!(
                lines.any(|line| line.trim_end() == key),
                "electron-app/electron-builder.yml has no top-level `{key}` section"
            );
            lines
                .take_while(|line| {
                    line.is_empty() || line.starts_with([' ', '\t']) || line.starts_with('#')
                })
                .map(|line| line.trim().to_string())
                .collect()
        }

        /// `ELECTRON_APP_PRODUCT_NAME` is the builder config's `productName`,
        /// and nothing in the config makes electron-builder name the installed
        /// app anything else (see the constant's documentation).
        #[test]
        #[serial_test::parallel(env)]
        fn product_name_is_the_one_electron_builder_installs_under() {
            let lines = builder_config_lines();
            let product_name_line = format!("productName: {ELECTRON_APP_PRODUCT_NAME}");
            assert!(
                lines.contains(&product_name_line),
                "electron-app/electron-builder.yml has no `{product_name_line}` line"
            );
            for key in ["executableName:", "menuCategory:"] {
                assert!(
                    !lines.iter().any(|line| line.starts_with(key)),
                    "electron-app/electron-builder.yml sets `{key}`, which moves the installed \
                     binary away from the paths `ah` searches"
                );
            }
            // electron-builder's `getWindowsInstallationDirName` names the
            // install directory after the product only for an assisted
            // (`oneClick: false`) or per-machine installer, and only when the
            // product name is within the character set below; otherwise it
            // uses `package.json`'s `name` (`agent-harbor-gui`).
            // The MSI is the only Windows installer.
            let section = builder_config_section("msi");
            assert!(
                section
                    .iter()
                    .any(|line| line == "oneClick: false" || line == "perMachine: true"),
                "the `msi` section of electron-app/electron-builder.yml sets neither \
                 `oneClick: false` nor `perMachine: true`, so its installer would not use \
                 {ELECTRON_APP_PRODUCT_NAME:?} as the install directory"
            );
            assert!(
                ELECTRON_APP_PRODUCT_NAME
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | ' ' | '.')),
                "the Windows installers would not use {ELECTRON_APP_PRODUCT_NAME:?} as the \
                 install directory"
            );
        }

        #[test]
        #[serial_test::parallel(env)]
        fn macos_bundle_is_found_in_an_applications_dir() {
            let applications = TempDir::new().unwrap();
            let binary = applications.path().join("Agent Harbor.app/Contents/MacOS/Agent Harbor");
            create_executable(&binary);

            let candidates = [macos_installed_electron_binary(applications.path())];
            assert_eq!(find_electron_binary_in(&candidates).unwrap(), binary);
        }

        /// `AgentHarbor.app` is the FSKit extension's Swift host, not
        /// Electron: a host with only that bundle has no Electron to find.
        #[test]
        #[serial_test::parallel(env)]
        fn macos_fskit_host_bundle_is_not_taken_for_electron() {
            let applications = TempDir::new().unwrap();
            create_executable(
                &applications.path().join("AgentHarbor.app/Contents/MacOS/AgentHarbor"),
            );

            let candidates = [macos_installed_electron_binary(applications.path())];
            match find_electron_binary_in(&candidates) {
                Err(NodejsInterpreterError::NotFound { message }) => assert!(
                    message.contains("Agent Harbor.app/Contents/MacOS/Agent Harbor"),
                    "the error should name the path searched: {message}"
                ),
                other => panic!("expected NotFound, got {other:?}"),
            }
        }

        /// The system Applications dir is searched first, the user's second.
        #[test]
        #[serial_test::parallel(env)]
        fn macos_user_applications_dir_is_searched_after_the_system_one() {
            let system = TempDir::new().unwrap();
            let user = TempDir::new().unwrap();
            let user_binary = user.path().join("Agent Harbor.app/Contents/MacOS/Agent Harbor");
            create_executable(&user_binary);
            let candidates = [
                macos_installed_electron_binary(system.path()),
                macos_installed_electron_binary(user.path()),
            ];
            assert_eq!(find_electron_binary_in(&candidates).unwrap(), user_binary);

            let system_binary = system.path().join("Agent Harbor.app/Contents/MacOS/Agent Harbor");
            create_executable(&system_binary);
            assert_eq!(find_electron_binary_in(&candidates).unwrap(), system_binary);
        }

        /// A bundle whose executable lost its executable bits is skipped.
        #[cfg(unix)]
        #[test]
        #[serial_test::parallel(env)]
        fn macos_bundle_without_an_executable_binary_is_skipped() {
            use std::os::unix::fs::PermissionsExt;
            let applications = TempDir::new().unwrap();
            let binary = applications.path().join("Agent Harbor.app/Contents/MacOS/Agent Harbor");
            create_executable(&binary);
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o644)).unwrap();

            let candidates = [macos_installed_electron_binary(applications.path())];
            assert!(find_electron_binary_in(&candidates).is_err());
        }

        /// Per-machine (Program Files) and per-user (`%LOCALAPPDATA%\Programs`)
        /// installs share one layout under their programs dir.
        #[test]
        #[serial_test::parallel(env)]
        fn windows_install_is_found_in_a_programs_dir() {
            let program_files = TempDir::new().unwrap();
            let user_programs = TempDir::new().unwrap();
            let binary = user_programs.path().join("Agent Harbor").join("Agent Harbor.exe");
            create_executable(&binary);

            let candidates = [
                windows_installed_electron_binary(program_files.path()),
                windows_installed_electron_binary(user_programs.path()),
            ];
            assert_eq!(find_electron_binary_in(&candidates).unwrap(), binary);
        }

        /// The old `AgentHarbor\AgentHarbor.exe` layout is not what the
        /// installers produce.
        #[test]
        #[serial_test::parallel(env)]
        fn windows_old_install_layout_is_not_found() {
            let program_files = TempDir::new().unwrap();
            create_executable(&program_files.path().join("AgentHarbor").join("AgentHarbor.exe"));

            let candidates = [windows_installed_electron_binary(program_files.path())];
            assert!(find_electron_binary_in(&candidates).is_err());
        }
    }

    /// `Auto` never offers the installed app's Electron (PKG-AREQ11, amended
    /// 2026-12-16): its RunAsNode fuse is off, so it would start the GUI.
    mod auto_choice {
        use super::*;

        #[test]
        fn auto_offers_the_system_node_and_never_the_installed_electron() {
            let electron =
                PathBuf::from("/Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor");
            let node = PathBuf::from("/opt/homebrew/bin/node");
            let candidates = auto_candidates(Some(electron.clone()), Some(node.clone()));
            assert_eq!(candidates.len(), 1, "{candidates:?}");
            assert_eq!(candidates[0].path, node);
            assert!(
                candidates[0].env_vars.iter().all(|(key, _)| key != "ELECTRON_RUN_AS_NODE"),
                "{candidates:?}"
            );
            assert!(
                candidates.iter().all(|c| c.path != electron),
                "{candidates:?}"
            );
        }

        #[test]
        fn with_no_node_on_path_auto_has_nothing_to_offer() {
            let electron =
                PathBuf::from("/Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor");
            assert!(auto_candidates(Some(electron), None).is_empty());
            assert!(auto_candidates(None, None).is_empty());
        }

        #[test]
        fn the_no_runtime_error_names_node_on_path_and_not_the_gui_app() {
            let message = auto_not_found_message(&[]);
            assert!(message.contains("Node.js 22.12 or newer"), "{message}");
            assert!(message.contains("PATH"), "{message}");
            assert!(message.contains("--nodejs-interpreter"), "{message}");
            assert!(!message.contains("GUI application"), "{message}");
        }
    }

    /// Runtime adequacy (`select_adequate_runtime` / `probe_runtime`).
    ///
    /// The runtimes here are fake: shell scripts that answer the capability
    /// probe the way a given Node.js or Electron would. That is justified
    /// because the subject is the selection (which runtime is probed, in what
    /// order, with which environment, and what is done with the answer), and
    /// reproducing it with real runtimes would need a Node.js 20.18 and a
    /// newer one installed side by side on every test host. Each fake checks
    /// that it was handed the real probe script, so the protocol between the
    /// probe and a runtime is still exercised. What the probe expression
    /// prints on a real Node.js is checked separately against the `node` the
    /// dev shell provides. Unix only: the fakes are `#!/bin/sh` scripts.
    #[cfg(unix)]
    mod runtime_adequacy {
        use super::*;

        /// A fake runtime at `dir/name` that prints `answer` to the probe.
        /// It exits 9 without answering unless it was given `-e` and the probe
        /// script (and, when `needs_run_as_node`, `ELECTRON_RUN_AS_NODE=1`,
        /// without which Electron would start its GUI instead). If `marker` is
        /// given, it also creates that file, recording that it was probed.
        fn fake_runtime(
            dir: &Path,
            name: &str,
            answer: &str,
            needs_run_as_node: bool,
            marker: Option<&Path>,
        ) -> PathBuf {
            let path = dir.join(name);
            let run_as_node_check = if needs_run_as_node {
                "[ \"$ELECTRON_RUN_AS_NODE\" = 1 ] || exit 9\n"
            } else {
                ""
            };
            let touch = marker.map(|m| format!("touch '{}'\n", m.display())).unwrap_or_default();
            let script = format!(
                "#!/bin/sh\n{touch}{run_as_node_check}\
                 [ \"$1\" = -e ] || exit 9\n\
                 case \"$2\" in *process.features.require_module*) ;; *) exit 9 ;; esac\n\
                 printf '%s' '{answer}'\n"
            );
            fs::write(&path, script).unwrap();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        /// An app built before PKG-AREQ5 (Electron 33, Node.js 20.18) cannot
        /// `require()` the ESM-only SDK: it is skipped, and system node runs
        /// the loop driver.
        #[test]
        #[serial_test::parallel(env)]
        fn a_too_old_electron_is_skipped_for_an_adequate_system_node() {
            let dir = TempDir::new().unwrap();
            let electron = fake_runtime(dir.path(), "Agent Harbor", "v20.18.3 false", true, None);
            let node = fake_runtime(dir.path(), "node", "v24.14.1 true", false, None);

            let selected = select_adequate_runtime(vec![
                NodejsCommand::from_electron(electron),
                NodejsCommand::new(node.clone()),
            ])
            .expect("system node is adequate");

            assert_eq!(selected, NodejsCommand::new(node));
        }

        /// An adequate bundled runtime is still preferred, and the runtimes
        /// after it are not even started.
        #[test]
        #[serial_test::parallel(env)]
        fn an_adequate_electron_is_kept_and_system_node_is_not_probed() {
            let dir = TempDir::new().unwrap();
            let marker = dir.path().join("node-was-probed");
            let electron = fake_runtime(dir.path(), "Agent Harbor", "v22.14.0 true", true, None);
            let node = fake_runtime(dir.path(), "node", "v24.14.1 true", false, Some(&marker));

            let selected = select_adequate_runtime(vec![
                NodejsCommand::from_electron(electron.clone()),
                NodejsCommand::new(node),
            ])
            .expect("Electron is adequate");

            assert_eq!(selected, NodejsCommand::from_electron(electron));
            assert!(!marker.exists(), "system node must not be probed");
        }

        /// The probe runs Electron with `ELECTRON_RUN_AS_NODE=1`: without it
        /// the fake refuses to answer, so it would be rejected.
        #[test]
        #[serial_test::parallel(env)]
        fn electron_is_probed_as_node() {
            let dir = TempDir::new().unwrap();
            let electron = fake_runtime(dir.path(), "Agent Harbor", "v22.14.0 true", true, None);

            assert_eq!(
                probe_runtime(&NodejsCommand::from_electron(electron.clone())),
                Ok(())
            );
            let without_run_as_node = probe_runtime(&NodejsCommand::new(electron));
            assert!(
                matches!(&without_run_as_node, Err(reason) if reason.contains("probe failed")),
                "{without_run_as_node:?}"
            );
        }

        /// With no adequate runtime, every one found is reported with the
        /// reason it was skipped, and the error says what is needed.
        #[test]
        #[serial_test::parallel(env)]
        fn no_adequate_runtime_reports_each_one_skipped() {
            let dir = TempDir::new().unwrap();
            let electron = fake_runtime(dir.path(), "Agent Harbor", "v20.18.3 false", true, None);
            let garbled = fake_runtime(dir.path(), "node", "Welcome", false, None);
            let missing = dir.path().join("no-such-node");

            let rejected = select_adequate_runtime(vec![
                NodejsCommand::from_electron(electron.clone()),
                NodejsCommand::new(garbled.clone()),
                NodejsCommand::new(missing.clone()),
            ])
            .expect_err("no runtime is adequate");

            let reasons: Vec<(&Path, &str)> = rejected
                .iter()
                .map(|(cmd, reason)| (cmd.path.as_path(), reason.as_str()))
                .collect();
            assert_eq!(reasons.len(), 3, "{reasons:?}");
            assert_eq!(reasons[0].0, electron.as_path());
            assert_eq!(
                reasons[0].1,
                "Node.js v20.18.3 cannot require() an ES module"
            );
            assert_eq!(reasons[1].0, garbled.as_path());
            assert!(reasons[1].1.contains("\"Welcome\""), "{}", reasons[1].1);
            assert_eq!(reasons[2].0, missing.as_path());
            assert!(
                reasons[2].1.starts_with("could not be started"),
                "{}",
                reasons[2].1
            );

            let help = rejected_runtimes_help(&rejected);
            assert!(help.contains("require() an ES module"), "{help}");
            assert!(help.contains(&electron.display().to_string()), "{help}");
            assert_eq!(rejected_runtimes_help(&[]), "");
        }

        /// A fake runtime at `dir/name` running the shell `body`.
        fn script_runtime(dir: &Path, name: &str, body: &str) -> PathBuf {
            let path = dir.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        /// Comfortably longer than the deadlines below, and short enough that a
        /// `sleep` they leave behind ends soon after the test.
        const OUTLIVES_THE_DEADLINE: &str = "6";
        const DEADLINE: Duration = Duration::from_millis(700);
        /// Well under [`OUTLIVES_THE_DEADLINE`]: a probe that took this long
        /// waited for the `sleep` rather than for its deadline.
        const BOUND: Duration = Duration::from_secs(4);

        /// A runtime that answers and exits while a process it started keeps
        /// its stdout open is judged by its answer as soon as it exits. Before,
        /// the read of its output waited for that process to end, holding the
        /// caller for as long as it lived.
        #[test]
        #[serial_test::parallel(env)]
        fn a_runtime_whose_child_holds_its_output_open_is_judged_when_it_exits() {
            let dir = TempDir::new().unwrap();
            let runtime = script_runtime(
                dir.path(),
                "node",
                &format!("sleep {OUTLIVES_THE_DEADLINE} &\nprintf '%s' 'v24.14.1 true'\nexit 0\n"),
            );

            let started = Instant::now();
            let verdict = probe_runtime_within(&NodejsCommand::new(runtime), BOUND);
            let elapsed = started.elapsed();

            assert_eq!(verdict, Ok(()));
            assert!(elapsed < BOUND, "the probe took {elapsed:?}");
        }

        /// Only the start of a runtime's output is read: a runtime that floods
        /// stdout is rejected for its answer, not read to the end.
        #[test]
        #[serial_test::parallel(env)]
        fn only_the_start_of_a_runtimes_output_is_read() {
            let dir = TempDir::new().unwrap();
            let runtime = script_runtime(
                dir.path(),
                "node",
                "head -c 1048576 /dev/zero | tr '\\0' x\n",
            );

            let verdict = probe_runtime_within(&NodejsCommand::new(runtime), BOUND);

            let Err(reason) = verdict else {
                panic!("a runtime that printed no answer must be rejected");
            };
            assert!(reason.starts_with("capability probe printed"), "{reason}");
            assert!(
                reason.len() < 2 * PROBE_OUTPUT_LIMIT as usize,
                "{}",
                reason.len()
            );
        }

        /// A runtime that never answers is killed and skipped at the deadline.
        #[test]
        #[serial_test::parallel(env)]
        fn a_runtime_that_hangs_is_skipped_at_the_deadline() {
            let dir = TempDir::new().unwrap();
            let runtime = script_runtime(
                dir.path(),
                "node",
                &format!("exec sleep {OUTLIVES_THE_DEADLINE}\n"),
            );

            let started = Instant::now();
            let verdict = probe_runtime_within(&NodejsCommand::new(runtime), DEADLINE);
            let elapsed = started.elapsed();

            assert!(
                matches!(&verdict, Err(reason) if reason.starts_with("did not answer the capability probe within")),
                "{verdict:?}"
            );
            assert!(elapsed >= DEADLINE, "the probe gave up after {elapsed:?}");
            assert!(elapsed < BOUND, "the probe took {elapsed:?}");
        }

        /// The async lookup gives the blocking lookup's answer, from inside a
        /// current-thread runtime (where a lookup on the calling worker would
        /// stall every other task).
        #[test]
        #[serial_test::parallel(env)]
        fn the_async_lookup_answers_as_the_blocking_one() {
            let dir = TempDir::new().unwrap();
            let node = script_runtime(dir.path(), "node", "printf '%s' 'v24.14.1 true'\n");
            let interpreter = NodejsInterpreter::Path(node);
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            assert_eq!(
                runtime.block_on(find_nodejs_interpreter_async(&interpreter)).unwrap(),
                find_nodejs_interpreter(&interpreter).unwrap()
            );
        }

        /// The probe expression, run by the dev shell's real `node`, reports
        /// that runtime's version and capability in the expected form. The dev
        /// shell's Node.js is 24, which has `require(esm)` unflagged.
        #[test]
        #[serial_test::parallel(env)]
        fn the_probe_reads_a_real_node() {
            use ah_process_output::ReliableOutput;

            let Ok(node) = find_system_node() else {
                panic!("the dev shell provides node on PATH");
            };
            let output =
                Command::new(&node).arg("-e").arg(REQUIRE_ESM_PROBE).reliable_output().unwrap();
            let stdout = String::from_utf8(output.stdout).unwrap();
            let (version, capable) = stdout.split_once(' ').expect(&stdout);
            assert!(version.starts_with('v'), "{stdout}");
            assert_eq!(capable, "true", "{stdout}");
            assert_eq!(probe_runtime(&NodejsCommand::new(node)), Ok(()));
        }

        /// A real `node` that cannot `require()` an ES module is rejected,
        /// both when it reports `require_module: false` and when it does not
        /// report the feature at all, as Node.js 20.18 (Electron 33, the app's
        /// runtime before PKG-AREQ5) does not.
        /// The second is made with a preload that hides the property, so the
        /// probe's `=== true` (absent means not adequate) is checked against
        /// a real runtime rather than a fake's canned answer.
        #[test]
        #[serial_test::parallel(env)]
        fn a_real_node_without_require_esm_is_rejected() {
            let Ok(node) = find_system_node() else {
                panic!("the dev shell provides node on PATH");
            };
            let with_options = |node_options: String| NodejsCommand {
                path: node.clone(),
                env_vars: vec![("NODE_OPTIONS".to_string(), node_options)],
                is_electron: false,
            };

            let disabled = probe_runtime(&with_options(
                "--no-experimental-require-module".to_string(),
            ));
            assert!(
                matches!(&disabled, Err(reason) if reason.ends_with("cannot require() an ES module")),
                "{disabled:?}"
            );

            let dir = TempDir::new().unwrap();
            let hide = dir.path().join("hide-require-module.cjs");
            fs::write(
                &hide,
                "Object.defineProperty(process.features, 'require_module', { value: undefined });\n",
            )
            .unwrap();
            let absent = probe_runtime(&with_options(format!("--require {}", hide.display())));
            assert!(
                matches!(&absent, Err(reason) if reason.ends_with("cannot require() an ES module")),
                "{absent:?}"
            );
        }
    }

    /// Test Auto mode fallback chain.
    #[test]
    #[serial_test::parallel(env)]
    fn test_auto_mode_fallback() {
        // Whatever this host has installed, Auto picks the node on PATH or
        // reports how to get one; it never picks the GUI app's Electron
        // (PKG-AREQ11, amended 2026-12-16).
        let result = find_nodejs_interpreter(&NodejsInterpreter::Auto);

        match result {
            Ok(cmd) => {
                assert!(!cmd.is_electron, "Auto chose an Electron: {cmd:?}");
                assert!(
                    cmd.env_vars.iter().all(|(k, _)| k != "ELECTRON_RUN_AS_NODE"),
                    "{cmd:?}"
                );
            }
            Err(NodejsInterpreterError::NotFound { message }) => {
                assert!(message.contains("Node.js"), "{message}");
            }
            Err(e) => {
                panic!("Unexpected error type: {:?}", e);
            }
        }
    }

    /// Test Electron mode when Electron is not installed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_electron_mode_not_installed() {
        // On most dev machines, Electron won't be installed at the expected locations
        let result = find_electron_binary();

        // Either it's found (CI with Electron) or returns NotFound error
        match result {
            Ok(path) => {
                assert!(path.exists());
            }
            Err(NodejsInterpreterError::NotFound { message }) => {
                assert!(message.contains("Could not find Electron"));
            }
            Err(e) => {
                panic!("Unexpected error type: {:?}", e);
            }
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_electron_automation_rejects_bare_electron_without_built_app() {
        let _lock = electron_resolution_lock();
        let _guard = EnvCwdGuard::capture();
        let temp_dir = TempDir::new().unwrap();
        let electron_app_dir = temp_dir.path().join("electron-app");
        fs::create_dir_all(&electron_app_dir).unwrap();
        let electron = temp_dir.path().join("node_modules").join("electron").join("dist").join(
            if cfg!(target_os = "windows") {
                "electron.exe"
            } else {
                "electron"
            },
        );
        create_executable(&electron);

        std::env::set_current_dir(temp_dir.path()).unwrap();
        std::env::set_var("AH_ELECTRON_PATH", &electron);

        let err = find_electron_for_automation().unwrap_err();
        match err {
            NodejsInterpreterError::NotFound { message } => {
                assert!(
                    message.contains("Resolved bare Electron binary"),
                    "unexpected error: {message}"
                );
                assert!(
                    message.contains("electron-app/dist-electron/index.js"),
                    "error should point at the missing built app entry: {message}"
                );
            }
            other => panic!("Expected NotFound error, got: {:?}", other),
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_electron_automation_passes_built_app_to_bare_electron() {
        let _lock = electron_resolution_lock();
        let _guard = EnvCwdGuard::capture();
        let temp_dir = TempDir::new().unwrap();
        let app_entry = temp_dir.path().join("electron-app").join("dist-electron").join("index.js");
        if let Some(parent) = app_entry.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&app_entry, "// built automation entry\n").unwrap();
        let electron = temp_dir.path().join("node_modules").join("electron").join("dist").join(
            if cfg!(target_os = "windows") {
                "electron.exe"
            } else {
                "electron"
            },
        );
        create_executable(&electron);

        std::env::set_current_dir(temp_dir.path()).unwrap();
        std::env::set_var("AH_ELECTRON_PATH", &electron);

        let config = find_electron_for_automation().unwrap();
        assert_eq!(config.binary_path, electron);
        assert_eq!(
            config.pre_args,
            vec![temp_dir.path().join("electron-app").to_string_lossy()]
        );
    }

    // ------------------------------------------------------------------
    // BPP-M2p: the automation host's errors name what is missing
    // (specs/Packaging.md § Package Hierarchy, last paragraph).
    // ------------------------------------------------------------------

    /// Restores AH_ACTIVATION_STORE besides AH_ELECTRON_PATH and the cwd.
    #[cfg(target_os = "linux")]
    struct StoreGuard(Option<std::ffi::OsString>);

    #[cfg(target_os = "linux")]
    impl Drop for StoreGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("AH_ACTIVATION_STORE", value),
                None => std::env::remove_var("AH_ACTIVATION_STORE"),
            }
        }
    }

    /// An empty activation store, a cwd with no checkout and no override:
    /// nothing to find unless this host has a system-wide install.
    #[cfg(target_os = "linux")]
    fn isolated_store(temp_dir: &TempDir) -> (PathBuf, StoreGuard) {
        let guard = StoreGuard(std::env::var_os("AH_ACTIVATION_STORE"));
        let store = temp_dir.path().join("store");
        fs::create_dir_all(&store).unwrap();
        std::env::set_var("AH_ACTIVATION_STORE", &store);
        std::env::remove_var("AH_ELECTRON_PATH");
        std::env::set_current_dir(temp_dir.path()).unwrap();
        (store, guard)
    }

    #[cfg(target_os = "linux")]
    fn system_install_present() -> bool {
        electron_binary_candidates().iter().skip(1).any(|candidate| candidate.is_file())
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env)]
    fn automation_without_the_app_names_the_agent_harbor_package() {
        let _lock = electron_resolution_lock();
        let _guard = EnvCwdGuard::capture();
        let temp_dir = TempDir::new().unwrap();
        let (store, _store_guard) = isolated_store(&temp_dir);
        assert!(
            !system_install_present(),
            "this host has a system-wide Agent Harbor app, which the test cannot hide"
        );

        match find_electron_for_automation() {
            Err(NodejsInterpreterError::AutomationHost(
                crate::automation_host::AutomationHostProblem::AppMissing { .. },
            )) => {}
            other => panic!("expected AutomationHost(AppMissing), got {other:?}"),
        }
        let text = find_electron_for_automation().unwrap_err().to_string();
        assert!(text.contains("agent-harbor package"), "{text}");
        assert!(
            text.contains(
                &store
                    .join("current/opt/agent-harbor/electron/agent-harbor-gui")
                    .display()
                    .to_string()
            ),
            "the error should name the package's path: {text}"
        );
        assert!(!text.contains("No Node.js interpreter"), "{text}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env)]
    fn automation_with_a_missing_library_names_it() {
        let patchelf = which("patchelf").expect("patchelf on PATH (the dev shell has it)");
        let _lock = electron_resolution_lock();
        let _guard = EnvCwdGuard::capture();
        let temp_dir = TempDir::new().unwrap();
        let (store, _store_guard) = isolated_store(&temp_dir);
        // A real executable, given one NEEDED entry no host has, standing in
        // for the package's Electron executable.
        let app = store.join("current/opt/agent-harbor/electron/agent-harbor-gui");
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        let ls = fs::canonicalize(which("ls").unwrap()).unwrap();
        fs::copy(&ls, &app).unwrap();
        // The store copy is read-only; patchelf rewrites the file in place.
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let status = Command::new(patchelf)
            .args(["--add-needed", "libah-test-missing.so.7"])
            .arg(&app)
            .status()
            .unwrap();
        assert!(status.success());

        match find_electron_for_automation() {
            Err(NodejsInterpreterError::AutomationHost(
                crate::automation_host::AutomationHostProblem::LibrariesMissing { binary, sonames },
            )) => {
                assert_eq!(binary, app);
                assert_eq!(sonames, vec!["libah-test-missing.so.7".to_string()]);
            }
            other => panic!("expected AutomationHost(LibrariesMissing), got {other:?}"),
        }

        // Vacuity guard: the same app with its libraries resolves.
        fs::copy(&ls, &app).unwrap();
        assert_eq!(find_electron_for_automation().unwrap().binary_path, app);
    }

    /// Test explicit Path mode with valid interpreter.
    #[test]
    #[serial_test::parallel(env)]
    fn test_explicit_path_mode() {
        let temp_dir = TempDir::new().unwrap();
        let test_node = temp_dir.path().join("my_node");

        // Create executable file
        File::create(&test_node).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&test_node).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&test_node, perms).unwrap();
        }

        let interpreter = NodejsInterpreter::Path(test_node.clone());
        let result = find_nodejs_interpreter(&interpreter);

        assert!(result.is_ok());
        let cmd = result.unwrap();
        assert_eq!(cmd.path, test_node);
        assert!(!cmd.is_electron);
        assert!(cmd.env_vars.is_empty());
    }

    /// Test explicit Path mode with Electron path.
    #[test]
    #[serial_test::parallel(env)]
    fn test_explicit_electron_path_mode() {
        let temp_dir = TempDir::new().unwrap();
        // Create a path that looks like Electron
        let electron_dir = temp_dir.path().join("Agent Harbor.app/Contents/MacOS");
        fs::create_dir_all(&electron_dir).unwrap();
        let test_electron = electron_dir.join("Agent Harbor");

        // Create executable file
        File::create(&test_electron).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&test_electron).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&test_electron, perms).unwrap();
        }

        let interpreter = NodejsInterpreter::Path(test_electron.clone());
        let result = find_nodejs_interpreter(&interpreter);

        assert!(result.is_ok());
        let cmd = result.unwrap();
        assert_eq!(cmd.path, test_electron);
        assert!(cmd.is_electron);
        assert!(cmd.env_vars.iter().any(|(k, v)| k == "ELECTRON_RUN_AS_NODE" && v == "1"));
    }
}
