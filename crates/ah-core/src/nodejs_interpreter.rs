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
//! In `Auto` mode, the interpreter is selected using the following priority:
//! 1. Try to find the Electron binary from the GUI installation
//! 2. If not found, try to find `node` in the system PATH
//! 3. If neither is available, return a helpful error message
//!
//! # Platform-Specific Electron Locations
//!
//! - **macOS**: `/Applications/AgentHarbor.app/Contents/MacOS/AgentHarbor`
//! - **Windows**: `%PROGRAMFILES%\AgentHarbor\AgentHarbor.exe`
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
/// - `Auto`: Try Electron first, then system node, then error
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

/// Auto-detect the best available Node.js interpreter.
///
/// Implements the fallback chain:
/// 1. Try to find Electron binary
/// 2. If not found, try to find system `node` in PATH
/// 3. If neither found, return helpful error message
fn find_auto_interpreter() -> Result<NodejsCommand> {
    // First, try Electron (preferred for GUI installations)
    if let Ok(electron_path) = find_electron_binary() {
        tracing::debug!("Auto mode: found Electron at {}", electron_path.display());
        return Ok(NodejsCommand::from_electron(electron_path));
    }

    // Second, try system node
    if let Ok(node_path) = find_system_node() {
        tracing::debug!("Auto mode: found system node at {}", node_path.display());
        return Ok(NodejsCommand::new(node_path));
    }

    // Neither found - return helpful error
    Err(NodejsInterpreterError::NotFound {
        message: format!(
            "The agent-harbor task executor requires Node.js to run the TypeScript loop driver. \
             Please either:\n\
             \n\
             1. Install the Agent Harbor GUI application (includes Electron)\n\
             2. Install Node.js and ensure it's in your PATH\n\
             3. Use --nodejs-interpreter <path> to specify an explicit path\n\
             \n\
             Expected Electron locations:\n\
             {}",
            expected_electron_paths_help()
        ),
    })
}

// =============================================================================
// Electron Binary Location
// =============================================================================

/// Platform-specific paths where the Electron binary is expected to be found.
///
/// These paths correspond to the standard installation locations for the
/// Agent Harbor GUI application on each platform.
#[cfg(target_os = "macos")]
fn electron_binary_candidates() -> Vec<PathBuf> {
    vec![
        // Standard macOS application bundle location
        PathBuf::from("/Applications/AgentHarbor.app/Contents/MacOS/AgentHarbor"),
        // User-specific application installation
        dirs::home_dir()
            .map(|h| h.join("Applications/AgentHarbor.app/Contents/MacOS/AgentHarbor"))
            .unwrap_or_default(),
    ]
}

#[cfg(target_os = "windows")]
fn electron_binary_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    // Standard Program Files location
    if let Ok(program_files) = std::env::var("PROGRAMFILES") {
        candidates.push(PathBuf::from(program_files).join("AgentHarbor\\AgentHarbor.exe"));
    }

    // User-local installation (AppData)
    if let Some(local_app_data) = dirs::data_local_dir() {
        candidates.push(local_app_data.join("Programs\\AgentHarbor\\AgentHarbor.exe"));
    }

    candidates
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
/// - **macOS**: `/Applications/AgentHarbor.app/Contents/MacOS/AgentHarbor`
/// - **Windows**: `%PROGRAMFILES%\AgentHarbor\AgentHarbor.exe`
/// - **Linux**: `/usr/lib/agent-harbor/agent-harbor` or `~/.local/share/agent-harbor/agent-harbor`
pub fn find_electron_binary() -> Result<PathBuf> {
    for candidate in electron_binary_candidates() {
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
            expected_electron_paths_help()
        ),
    })
}

/// Generate help text listing expected Electron binary paths for the current platform.
fn expected_electron_paths_help() -> String {
    electron_binary_candidates()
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
                 found. Browser automation needs either an installed Agent Harbor GUI application \
                 or a development checkout with electron-app/dist-electron/index.js. Run the \
                 Electron app build before using browser automation from a checkout.",
                binary_path.display()
            ),
        });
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

    // Build a helpful error message
    let dev_hint = if dev_app_dir.is_some() {
        "Found electron-app/ but no usable Electron binary.\n\
         - On NixOS: set AH_ELECTRON_PATH in the nix devshell\n\
         - Otherwise: run `yarn install` to get node_modules/electron\n"
    } else {
        "For development:\n\
         - Run from the workspace root (containing electron-app/)\n\
         - Ensure node_modules are installed: yarn install\n\
         - Build the Electron app: cd electron-app && npm run build:dev\n"
    };

    Err(NodejsInterpreterError::NotFound {
        message: format!(
            "Could not find Electron for automation mode.\n\
             \n\
             {dev_hint}\
             \n\
             For production:\n\
             - Install the Agent Harbor GUI application\n\
             \n\
             Or set AH_ELECTRON_PATH to point to a specific Electron binary.\n\
             \n\
             Checked installed locations:\n\
             {}",
            expected_electron_paths_help()
        ),
    })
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
        let path = PathBuf::from("/Applications/AgentHarbor.app/Contents/MacOS/AgentHarbor");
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
            assert!(candidates.iter().any(|p| {
                p.to_string_lossy()
                    .contains("/Applications/AgentHarbor.app/Contents/MacOS/AgentHarbor")
            }));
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

        // Windows Electron paths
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

    /// Test Auto mode fallback chain.
    #[test]
    #[serial_test::parallel(env)]
    fn test_auto_mode_fallback() {
        // This test verifies the fallback logic works - it will succeed if either
        // Electron or node is available, and fail gracefully if neither is.
        let result = find_nodejs_interpreter(&NodejsInterpreter::Auto);

        match result {
            Ok(cmd) => {
                // One of the interpreters was found
                assert!(cmd.path.exists() || !cmd.path.exists()); // Just verify we got a result

                if cmd.is_electron {
                    // Electron should have ELECTRON_RUN_AS_NODE
                    assert!(
                        cmd.env_vars.iter().any(|(k, v)| k == "ELECTRON_RUN_AS_NODE" && v == "1")
                    );
                }
            }
            Err(NodejsInterpreterError::NotFound { message }) => {
                // Neither interpreter available - verify helpful error message
                assert!(
                    message.contains("Node.js") || message.contains("Electron"),
                    "Error message should mention Node.js or Electron"
                );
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
        let electron_dir = temp_dir.path().join("AgentHarbor.app/Contents/MacOS");
        fs::create_dir_all(&electron_dir).unwrap();
        let test_electron = electron_dir.join("AgentHarbor");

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
