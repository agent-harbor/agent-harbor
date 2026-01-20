// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build command implementation for generating rustdoc JSON from test targets.
//!
//! This module provides the core functionality for the `build` subcommand, which uses
//! `cargo rustdoc` with nightly features to generate JSON documentation for test targets.
//! The JSON output contains structured information about all test functions that can be
//! parsed to build a test catalog.
//!
//! # Requirements
//!
//! - Rust nightly toolchain must be available. This can be:
//!   - Installed via rustup: `rustup toolchain install nightly`
//!   - Provided by Nix (the current Rust must be a nightly version)
//! - The workspace must have valid Cargo.toml configuration
//!
//! # Output
//!
//! Generated JSON files are placed in `target/doc/<crate_name>.json` for each crate
//! with test targets in the workspace.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};

/// Result of a successful build operation.
///
/// This struct is returned from `execute_build` and contains information about
/// the build operation that callers may want to use for reporting, caching, or
/// further processing.
#[derive(Debug)]
pub struct BuildResult {
    /// The nightly toolchain version that was used (e.g., "rustc 1.XX.0-nightly (abc123 YYYY-MM-DD)").
    ///
    /// This can be useful for logging, cache invalidation, or ensuring reproducibility.
    #[allow(dead_code)] // Part of public API, will be used by callers
    pub toolchain_version: String,
    /// Paths to the generated JSON files.
    pub json_files: Vec<PathBuf>,
}

/// Configuration for the build command.
#[derive(Debug, Default)]
pub struct BuildConfig {
    /// Path to the workspace root. If None, uses current directory.
    pub workspace_path: Option<PathBuf>,
    /// Force rebuild even if cache is valid (reserved for future use).
    pub force: bool,
}

impl BuildConfig {
    /// Create a new BuildConfig with the given workspace path.
    pub fn new(workspace_path: Option<PathBuf>, force: bool) -> Self {
        Self {
            workspace_path,
            force,
        }
    }

    /// Get the effective workspace path (defaults to current directory).
    pub fn effective_workspace_path(&self) -> Result<PathBuf> {
        match &self.workspace_path {
            Some(path) => {
                let canonical = std::fs::canonicalize(path).with_context(|| {
                    format!("Failed to resolve workspace path: {}", path.display())
                })?;
                Ok(canonical)
            }
            None => std::env::current_dir().context("Failed to get current directory"),
        }
    }
}

/// Information about how to invoke the nightly toolchain.
#[derive(Debug, Clone)]
pub struct NightlyToolchain {
    /// The version string (e.g., "rustc 1.XX.0-nightly (abc123 YYYY-MM-DD)")
    pub version: String,
    /// Whether to use "+nightly" argument (rustup style) or invoke cargo directly (Nix style)
    pub use_toolchain_arg: bool,
    /// Explicit path to the nightly cargo binary (for Nix environments with multiple toolchains)
    pub nightly_path: Option<PathBuf>,
}

/// Check if the nightly toolchain is available and determine how to invoke it.
///
/// This function tries multiple strategies to find a nightly toolchain:
/// 1. Try `rustc +nightly --version` (rustup-managed environments)
/// 2. Try `rustc --version` and check if it's already a nightly version (Nix-managed environments)
/// 3. Search PATH for any rustc that is a nightly version (Nix with both stable and nightly)
///
/// # Returns
///
/// Returns a `NightlyToolchain` struct containing the version and invocation strategy.
///
/// # Errors
///
/// Returns an error if no nightly toolchain is available, with instructions on how to install it.
pub fn detect_nightly_toolchain() -> Result<NightlyToolchain> {
    // Strategy 1: Try rustup-style invocation with +nightly
    if let Ok(output) = Command::new("rustc").args(["+nightly", "--version"]).output() {
        if output.status.success() {
            let version = String::from_utf8(output.stdout)
                .context("Invalid UTF-8 in rustc version output")?
                .trim()
                .to_string();

            // Verify it's actually a nightly version
            if version.contains("nightly") {
                return Ok(NightlyToolchain {
                    version,
                    use_toolchain_arg: true,
                    nightly_path: None,
                });
            }
        }
    }

    // Strategy 2: Check if the default rustc is already a nightly version (Nix-managed)
    let output = Command::new("rustc")
        .arg("--version")
        .output()
        .context("Failed to execute rustc --version")?;

    if output.status.success() {
        let version = String::from_utf8(output.stdout)
            .context("Invalid UTF-8 in rustc version output")?
            .trim()
            .to_string();

        if version.contains("nightly") {
            return Ok(NightlyToolchain {
                version,
                use_toolchain_arg: false,
                nightly_path: None,
            });
        }
    }

    // Strategy 3: Search PATH for any nightly rustc (Nix with both stable and nightly in PATH)
    if let Ok(path_var) = std::env::var("PATH") {
        for path_entry in path_var.split(':') {
            let rustc_path = Path::new(path_entry).join("rustc");
            if rustc_path.exists() {
                if let Ok(output) = Command::new(&rustc_path).arg("--version").output() {
                    if output.status.success() {
                        let version =
                            String::from_utf8(output.stdout).unwrap_or_default().trim().to_string();

                        if version.contains("nightly") {
                            // Found a nightly rustc, derive the cargo path from it
                            let cargo_path = Path::new(path_entry).join("cargo");
                            if cargo_path.exists() {
                                return Ok(NightlyToolchain {
                                    version,
                                    use_toolchain_arg: false,
                                    nightly_path: Some(cargo_path),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Get the default version for the error message
    let default_version = Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_else(|| "unknown".to_string());

    bail!(
        "Rust nightly toolchain is required but only stable/beta is available.\n\
        Current version: {}\n\n\
        If using rustup, install nightly with:\n  \
        rustup toolchain install nightly\n\n\
        If using Nix, ensure your flake provides a nightly Rust toolchain.",
        default_version.trim()
    );
}

/// Run cargo rustdoc with the appropriate flags to generate JSON output for test targets.
///
/// The command executed is:
/// ```text
/// RUSTDOCFLAGS="--document-private-items" cargo [+nightly] rustdoc \
///     -Z unstable-options --tests --output-format json --workspace
/// ```
///
/// The `+nightly` argument is included only when using rustup-managed toolchains.
///
/// # Arguments
///
/// * `workspace_path` - The path to the workspace root where cargo will be invoked.
/// * `toolchain` - Information about the nightly toolchain to use.
///
/// # Errors
///
/// Returns an error if cargo rustdoc fails, including the stderr output for debugging.
fn run_cargo_rustdoc(workspace_path: &Path, toolchain: &NightlyToolchain) -> Result<Output> {
    // Use explicit nightly cargo path if available, otherwise use "cargo" from PATH
    let mut cmd = if let Some(ref nightly_path) = toolchain.nightly_path {
        let cargo_dir = nightly_path.parent().expect("cargo path should have parent dir");
        // Also set RUSTC and RUSTDOC to use the nightly versions from the same directory
        // This ensures cargo doesn't delegate to stable rustdoc
        let rustc_path = cargo_dir.join("rustc");
        let rustdoc_path = cargo_dir.join("rustdoc");

        let mut c = Command::new(nightly_path);
        if rustc_path.exists() {
            c.env("RUSTC", &rustc_path);
        }
        if rustdoc_path.exists() {
            c.env("RUSTDOC", &rustdoc_path);
        }
        c
    } else {
        Command::new("cargo")
    };

    // Add +nightly only for rustup-managed environments
    if toolchain.use_toolchain_arg {
        cmd.arg("+nightly");
    }

    // Note: -Z unstable-options must come BEFORE the subcommand
    // cargo rustdoc doesn't support --workspace, so we document the default package
    // (or use -p to specify a package). For workspace support, iterate over packages.
    // We use --lib to document the library target which includes #[cfg(test)] modules
    // when compiled with --cfg test in RUSTDOCFLAGS.
    cmd.args([
        "rustdoc",
        "-Z",
        "unstable-options",
        "--lib",
        "--output-format",
        "json",
    ]);

    // Set RUSTDOCFLAGS to document private items (test functions are often private)
    cmd.env("RUSTDOCFLAGS", "--document-private-items");

    // Set the working directory to the workspace root
    cmd.current_dir(workspace_path);

    let output = cmd.output().context("Failed to execute cargo rustdoc command")?;

    Ok(output)
}

/// Find all generated JSON files in the target/doc directory.
///
/// After running cargo rustdoc with JSON output, the JSON files are placed in
/// `target/doc/<crate_name>.json`. This function scans that directory and returns
/// paths to all JSON files found.
///
/// # Arguments
///
/// * `workspace_path` - The path to the workspace root.
///
/// # Returns
///
/// A vector of paths to JSON files, or an empty vector if none are found.
fn find_generated_json_files(workspace_path: &Path) -> Result<Vec<PathBuf>> {
    let doc_dir = workspace_path.join("target").join("doc");

    if !doc_dir.exists() {
        return Ok(Vec::new());
    }

    let mut json_files = Vec::new();

    let entries = std::fs::read_dir(&doc_dir)
        .with_context(|| format!("Failed to read target/doc directory: {}", doc_dir.display()))?;

    for entry in entries {
        let entry = entry.context("Failed to read directory entry")?;
        let path = entry.path();

        // Check if it's a .json file (not a directory)
        if path.is_file() {
            if let Some(ext) = path.extension() {
                if ext == "json" {
                    json_files.push(path);
                }
            }
        }
    }

    // Sort for consistent output
    json_files.sort();

    Ok(json_files)
}

/// Execute the build command to generate rustdoc JSON for test targets.
///
/// This is the main entry point for the build functionality. It:
/// 1. Detects and validates the nightly toolchain
/// 2. Runs cargo rustdoc with appropriate flags
/// 3. Collects paths to generated JSON files
///
/// # Arguments
///
/// * `config` - Configuration for the build operation.
///
/// # Returns
///
/// A `BuildResult` containing the toolchain version and paths to generated JSON files.
///
/// # Errors
///
/// Returns an error if:
/// - Nightly toolchain is not available
/// - The workspace path is invalid
/// - cargo rustdoc fails
pub fn execute_build(config: &BuildConfig) -> Result<BuildResult> {
    // Step 1: Detect nightly toolchain
    let toolchain = detect_nightly_toolchain()?;
    println!("Using {}", toolchain.version);

    // Step 2: Resolve workspace path
    let workspace_path = config.effective_workspace_path()?;

    // Verify it looks like a Rust workspace/project
    let cargo_toml = workspace_path.join("Cargo.toml");
    if !cargo_toml.exists() {
        bail!(
            "No Cargo.toml found at {}. Please run this command from a Rust project directory \
            or specify --path to a valid workspace.",
            workspace_path.display()
        );
    }

    // Log force flag for future use (cache invalidation)
    if config.force {
        println!("Force rebuild requested (cache invalidation not yet implemented)");
    }

    // Step 3: Run cargo rustdoc
    println!("Running cargo rustdoc to generate JSON documentation for test targets...");
    let output = run_cargo_rustdoc(&workspace_path, &toolchain)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);

        // Provide a helpful error message with both stdout and stderr
        let mut error_msg = format!("cargo rustdoc failed with status: {}", output.status);

        if !stderr.is_empty() {
            error_msg.push_str("\n\n--- stderr ---\n");
            error_msg.push_str(&stderr);
        }

        if !stdout.is_empty() {
            error_msg.push_str("\n\n--- stdout ---\n");
            error_msg.push_str(&stdout);
        }

        bail!("{error_msg}");
    }

    // Step 4: Find generated JSON files
    let json_files = find_generated_json_files(&workspace_path)?;

    if json_files.is_empty() {
        println!("Warning: No JSON files were generated in target/doc/");
        println!(
            "This may indicate that the project has no test targets or that rustdoc did not produce JSON output."
        );
    } else {
        println!("\nGenerated JSON files:");
        for path in &json_files {
            println!("  {}", path.display());
        }
    }

    Ok(BuildResult {
        toolchain_version: toolchain.version,
        json_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies BuildConfig defaults to None workspace and no force.
    #[test]
    fn test_build_config_default() {
        let config = BuildConfig::default();
        assert!(config.workspace_path.is_none());
        assert!(!config.force);
    }

    /// Verifies BuildConfig::new properly sets workspace_path and force flag.
    #[test]
    fn test_build_config_new() {
        let config = BuildConfig::new(Some(PathBuf::from("/tmp/test")), true);
        assert_eq!(config.workspace_path, Some(PathBuf::from("/tmp/test")));
        assert!(config.force);
    }

    /// Verifies effective_workspace_path uses current directory when None.
    #[test]
    fn test_effective_workspace_path_uses_current_dir_when_none() {
        let config = BuildConfig::default();
        let result = config.effective_workspace_path();
        // Should succeed and return current directory
        assert!(result.is_ok());
        let path = result.unwrap();
        assert!(path.is_absolute());
    }

    /// Verifies effective_workspace_path returns error for invalid path.
    #[test]
    fn test_effective_workspace_path_with_invalid_path() {
        let config = BuildConfig::new(Some(PathBuf::from("/nonexistent/path/12345")), false);
        let result = config.effective_workspace_path();
        // Should fail because the path doesn't exist
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("Failed to resolve workspace path"));
    }
}
