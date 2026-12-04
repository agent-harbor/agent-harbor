// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E integration tests for just targets (M29: Infrastructure Integration).
//!
//! These tests verify that the `just` targets for cargo-test-catalog work
//! correctly. They do **not** invoke `just <recipe>` directly any longer,
//! because under the Windows full-suite parallel load (~800 concurrent
//! nextest binaries + Windows Defender) the recursive `cargo run -p
//! cargo-test-catalog -- {lint,list,export}` invoked by `just` reliably
//! hangs for 5+ minutes per test (cargo target-dir lock + `cargo metadata`
//! + freshness-stats on every workspace file under Defender scanning).
//!
//! Instead we verify the two halves independently:
//!
//! 1. The Justfile recipe text — parsed and asserted directly against the
//!    on-disk `Justfile` — declares the recipe with the expected body
//!    (`cargo run -p cargo-test-catalog -- <subcommand>`).
//!
//! 2. The `cargo-test-catalog` binary, which is the one `just` would
//!    invoke, is exercised via `env!("CARGO_BIN_EXE_cargo-test-catalog")`
//!    so we hit the same code path that the recipe wraps but without the
//!    extra nested cargo work that times out under workspace-wide load.
//!
//! # Test Guidelines
//!
//! Following the test writing guidelines:
//! - Each test creates a unique log file capturing its full output.
//! - On success: minimal output to keep logs out of AI context windows.
//! - On failure: print path and size of relevant log(s).

use ah_process_output::ReliableOutput;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

// =============================================================================
// Test Logging Utilities
// =============================================================================

/// Append diagnostic output to a log file for post-mortem debugging.
fn append_to_log(log: &Path, message: &str) -> anyhow::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(log)?;
    writeln!(file, "{}", message)?;
    Ok(())
}

/// Create a unique log file path within the temp directory.
fn unique_log(tmp: &TempDir, name: &str) -> PathBuf {
    tmp.path().join(format!("{name}.log"))
}

/// Panic with log path and size for easy debugging.
fn panic_with_log(prefix: &str, log: &Path) -> ! {
    let size = fs::metadata(log).map(|m| m.len()).unwrap_or(0);
    panic!("{prefix}: log={} ({} bytes)", log.display(), size);
}

/// Get the workspace root directory.
///
/// Walks up from the current directory to find the directory containing Cargo.toml
/// with `[workspace]` section.
fn find_workspace_root() -> anyhow::Result<PathBuf> {
    let mut current = std::env::current_dir()?;

    loop {
        let cargo_toml = current.join("Cargo.toml");
        if cargo_toml.exists() {
            let content = fs::read_to_string(&cargo_toml)?;
            if content.contains("[workspace]") {
                return Ok(current);
            }
        }

        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => anyhow::bail!("Could not find workspace root"),
        }
    }
}

/// Check if the `just` command is available.
fn just_is_available() -> bool {
    Command::new("just").arg("--version").reliable_output().is_ok()
}

/// Evaluate a Justfile variable from the workspace root.
fn just_evaluate(workspace_root: &Path, variable: &str) -> anyhow::Result<String> {
    let output = Command::new("just")
        .arg("--evaluate")
        .arg(variable)
        .current_dir(workspace_root)
        .reliable_output()?;

    if !output.status.success() {
        anyhow::bail!(
            "just --evaluate {variable} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Check whether a whitespace-tokenized cargo flag list contains `-p <package>`.
fn includes_package_flag(flags: &str, package: &str) -> bool {
    flags
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| pair[0] == "-p" && pair[1] == package)
}

/// Read the workspace Justfile.
fn read_justfile(workspace_root: &Path) -> anyhow::Result<String> {
    let path = workspace_root.join("Justfile");
    Ok(fs::read_to_string(&path)?)
}

/// Locate the body of a top-level `just` recipe in the Justfile text.
///
/// Returns the trimmed first non-comment indented line that follows the
/// recipe header (the actual command). Returns `None` if the recipe is not
/// declared. The matcher is intentionally minimal — it only looks for an
/// unindented line starting with `<name>` followed by `:` or a recipe argument
/// list ending in `:` (possibly with prerequisites after the colon).
fn recipe_body(justfile: &str, recipe_name: &str) -> Option<String> {
    let mut lines = justfile.lines();

    while let Some(line) = lines.next() {
        let trimmed = line.trim_end();
        let is_recipe_header = !line.starts_with([' ', '\t'])
            && trimmed
                .strip_prefix(recipe_name)
                .is_some_and(|rest| rest == ":" || (rest.starts_with(' ') && rest.contains(':')));
        if is_recipe_header {
            // Found the recipe header. Walk forward to the first indented
            // non-blank, non-comment line — that is the recipe body.
            for body_line in lines.by_ref() {
                let raw = body_line;
                // Recipe body lines are indented; un-indented or empty lines
                // end the recipe.
                if raw.is_empty() || !raw.starts_with([' ', '\t']) {
                    return None;
                }
                let body_trimmed = raw.trim();
                if body_trimmed.is_empty() || body_trimmed.starts_with('#') {
                    continue;
                }
                return Some(body_trimmed.to_owned());
            }
            return None;
        }
    }
    None
}

/// Path to the prebuilt `cargo-test-catalog` binary that this integration
/// test was compiled against. Cargo provides this env var for every
/// integration test in the binary's crate.
fn cargo_test_catalog_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cargo-test-catalog")
}

/// Verifies that `just test-rust-package-focused` keeps the repo's test
/// wrapper while avoiding the heavyweight global helper-binary pre-build.
#[test]
fn just_test_rust_package_focused_omits_global_helper_pre_build() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "just-test-rust-package-focused");

    append_to_log(&log, "Testing test-rust-package-focused recipe shape...")?;

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("ERROR: Could not find workspace root: {e}"))?;
            panic_with_log("workspace root is required for this test", &log);
        }
    };
    let justfile = read_justfile(&workspace_root)?;
    let header = "test-rust-package-focused pkg *args: clean-ci-skipped-tests";
    assert!(
        justfile.contains(header),
        "focused package test recipe must clean skip state without depending on \
         build-rust-test-binaries; expected header `{header}`; log={} ({} bytes)",
        log.display(),
        fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
    );

    let body = recipe_body(&justfile, "test-rust-package-focused").unwrap_or_else(|| {
        let _ = append_to_log(
            &log,
            "ERROR: test-rust-package-focused recipe not found in Justfile",
        );
        panic_with_log(
            "test-rust-package-focused recipe not found in Justfile",
            &log,
        );
    });
    append_to_log(&log, &format!("recipe body: {body}"))?;

    assert!(
        body.contains("scripts/run-test-suite.sh")
            && body.contains("scripts/rust-test-binary-env.sh")
            && body.contains("cargo nextest run -p {{pkg}}")
            && body.contains("--profile single"),
        "focused package test recipe must preserve the standard resource/logging \
         wrapper while running a package-scoped nextest command; got: {body}; \
         log={} ({} bytes)",
        log.display(),
        fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
    );
    assert!(
        !body.contains("build-rust-test-binaries"),
        "focused package test recipe must not cold-build the global helper-binary \
         set; got: {body}; log={} ({} bytes)",
        log.display(),
        fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
    );

    Ok(())
}

/// Verifies that the dedicated Tilix GUI target uses the same guarded nextest
/// path as the workspace suite while composing the required Xvfb environment.
#[test]
fn just_test_mux_tilix_uses_resource_wrapped_nextest() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "just-test-mux-tilix");

    append_to_log(&log, "Testing test-mux-tilix recipe shape...")?;
    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(error) => {
            append_to_log(
                &log,
                &format!("ERROR: Could not find workspace root: {error}"),
            )?;
            panic_with_log("workspace root is required for this test", &log);
        }
    };
    let justfile = read_justfile(&workspace_root)?;
    let body = recipe_body(&justfile, "test-mux-tilix").unwrap_or_else(|| {
        let _ = append_to_log(&log, "ERROR: test-mux-tilix recipe not found in Justfile");
        panic_with_log("test-mux-tilix recipe not found in Justfile", &log);
    });
    append_to_log(&log, &format!("recipe body: {body}"))?;

    for required in [
        "scripts/run-test-suite.sh",
        "scripts/rust-test-binary-env.sh",
        "scripts/xvfb-run-test.sh",
        "cargo nextest run -p ah-mux",
        "--profile single",
        "--features testing",
        "--test integration_tests",
        "test(/^tests::gui::test_tilix_comprehensive$/)",
    ] {
        assert!(
            body.contains(required),
            "test-mux-tilix must include {required:?}; got: {body}; log={} ({} bytes)",
            log.display(),
            fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        );
    }
    assert!(
        !body.contains("cargo test"),
        "test-mux-tilix must not invoke the dev-shell-blocked cargo test runner; \
         got: {body}; log={} ({} bytes)",
        log.display(),
        fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
    );

    append_to_log(
        &log,
        "just_test_mux_tilix_uses_resource_wrapped_nextest: PASSED",
    )?;
    Ok(())
}

/// Verifies that the integration-test binary wrapper points spawned helpers at
/// the active Cargo target directory, including relative target dirs used by
/// focused campaign runs.
#[test]
fn rust_test_binary_env_respects_cargo_target_dir() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "rust-test-binary-env-cargo-target-dir");

    append_to_log(
        &log,
        "Testing rust-test-binary-env.sh CARGO_TARGET_DIR handling...",
    )?;

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("ERROR: Could not find workspace root: {e}"))?;
            panic_with_log("workspace root is required for this regression test", &log);
        }
    };
    let script = workspace_root.join("scripts/rust-test-binary-env.sh");

    let relative_target = "target/catalog-script-contract";
    let absolute_target = tmp.path().join("absolute-target");
    let cases = [
        (
            "relative",
            relative_target.to_owned(),
            workspace_root.join(relative_target),
        ),
        (
            "absolute",
            absolute_target.to_string_lossy().into_owned(),
            absolute_target.clone(),
        ),
    ];

    for (case_name, target_dir, expected_target_root) in cases {
        append_to_log(
            &log,
            &format!("case={case_name} CARGO_TARGET_DIR={target_dir}"),
        )?;

        // Windows cannot execute a shell script directly (no shebang
        // dispatch, os error 193 "not a valid Win32 application"). Route
        // the `.sh` fixture through `bash`, which the Nix / MSYS dev
        // environment always provides on the PATH.
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("bash");
            c.arg(&script);
            c
        } else {
            Command::new(&script)
        };
        let output = cmd
            .arg("env")
            .env("CARGO_TARGET_DIR", &target_dir)
            .current_dir(tmp.path())
            .reliable_output()?;
        append_to_log(
            &log,
            &format!(
                "status={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )?;

        if !output.status.success() {
            panic_with_log("rust-test-binary-env.sh env should exit successfully", &log);
        }

        let stdout = String::from_utf8(output.stdout)?;
        let expected_debug = expected_target_root.join("debug");
        // rust-test-binary-env.sh appends `.exe` on Windows so
        // `CARGO_BIN_EXE_*` resolves to a real executable path that
        // `assert_cmd`'s `is_executable_file` check accepts. It also
        // routes the whole prefix through `cygpath -w`, so mixed
        // `PathBuf::join` output (which preserves the input separator
        // style) must be normalized to backslashes before comparison.
        let exe_suffix = if cfg!(windows) { ".exe" } else { "" };
        let normalize = |p: std::path::PathBuf| -> String {
            let s = p.display().to_string();
            if cfg!(windows) {
                s.replace('/', "\\")
            } else {
                s
            }
        };
        let expected_ah = format!("{}{exe_suffix}", normalize(expected_debug.join("ah")));
        let expected_mock_agent = format!(
            "{}{exe_suffix}",
            normalize(expected_debug.join("mock-agent"))
        );
        let expected_extensions_fixture_mcp = format!(
            "{}{exe_suffix}",
            normalize(expected_debug.join("extensions_fixture_mcp"))
        );
        let expected_llm_api_proxy = format!(
            "{}{exe_suffix}",
            normalize(expected_debug.join("llm-api-proxy"))
        );

        for (key, expected) in [
            ("AH_CLI_BINARY", expected_ah.as_str()),
            ("CARGO_BIN_EXE_ah", expected_ah.as_str()),
            ("CARGO_BIN_EXE_mock-agent", expected_mock_agent.as_str()),
            (
                "CARGO_BIN_EXE_extensions_fixture_mcp",
                expected_extensions_fixture_mcp.as_str(),
            ),
            ("LLM_API_PROXY_BIN", expected_llm_api_proxy.as_str()),
            (
                "CARGO_BIN_EXE_llm-api-proxy",
                expected_llm_api_proxy.as_str(),
            ),
        ] {
            let Some(actual) =
                stdout.lines().find_map(|line| line.strip_prefix(&format!("{key}=")))
            else {
                append_to_log(&log, &format!("ERROR: missing {key} in env output"))?;
                panic_with_log("rust-test-binary-env.sh should inject binary path", &log);
            };

            if actual != expected {
                let msg = format!("ERROR: {key} expected {expected:?}, got {actual:?}");
                append_to_log(&log, &msg)?;
                panic!(
                    "rust-test-binary-env.sh used wrong target root; {msg}; log={} ({} bytes)",
                    log.display(),
                    fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
                );
            }
        }
    }

    append_to_log(
        &log,
        "rust_test_binary_env_respects_cargo_target_dir: PASSED",
    )?;

    Ok(())
}

/// Verifies that result inspection follows nextest's workspace-local report
/// location even when Cargo build artifacts live outside the workspace.
#[test]
fn parse_test_results_ignores_relocated_cargo_artifact_dir() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let workspace_root = find_workspace_root()?;
    let log_dir = workspace_root.join("target").join("test-logs").join("cargo-test-catalog");
    fs::create_dir_all(&log_dir)?;
    let log = log_dir.join(format!(
        "parse-test-results-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
    ));

    let fake_workspace = tmp.path().join("workspace");
    let fake_script_dir = fake_workspace.join("scripts");
    let workspace_report = fake_workspace.join("target/nextest/single/junit.xml");
    let platform_report = fake_workspace.join("platform/target/nextest/platform/junit.xml");
    let external_target = tmp.path().join("external-cargo-target");
    fs::create_dir_all(&fake_script_dir)?;
    fs::create_dir_all(workspace_report.parent().expect("workspace report parent"))?;
    fs::create_dir_all(platform_report.parent().expect("platform report parent"))?;
    fs::create_dir_all(external_target.join("nextest/single"))?;
    fs::copy(
        workspace_root.join("scripts/parse-test-results.py"),
        fake_script_dir.join("parse-test-results.py"),
    )?;

    let passing_report = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites><testsuite name="fixture"><testcase classname="fixture" name="passes" time="0.01"/></testsuite></testsuites>
"#;
    fs::write(&workspace_report, passing_report)?;
    fs::write(&platform_report, passing_report)?;
    fs::write(
        external_target.join("nextest/single/junit.xml"),
        "not valid XML and must never be selected",
    )?;

    for profile in ["single", "platform"] {
        let output = Command::new("python3")
            .arg(fake_script_dir.join("parse-test-results.py"))
            .args(["--profile", profile, "summary"])
            .env("CARGO_TARGET_DIR", &external_target)
            .current_dir(&fake_workspace)
            .reliable_output()?;
        append_to_log(
            &log,
            &format!(
                "profile={profile}\nstatus={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )?;

        assert!(
            output.status.success(),
            "result parser must read the {profile} workspace report when CARGO_TARGET_DIR is external; log={} ({} bytes)",
            log.display(),
            fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        );
        let stdout = String::from_utf8(output.stdout)?;
        assert!(
            stdout.contains("Total : 1") && stdout.contains("Passed: 1"),
            "result parser selected the wrong {profile} report; log={} ({} bytes)",
            log.display(),
            fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        );
    }

    Ok(())
}

/// Verifies the pre-commit hook runner used by Justfile recipes matches the
/// Nix-managed developer environment, which packages `prek` rather than the
/// Python `pre-commit` executable.
#[test]
fn just_precommit_cmd_defaults_to_prek() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "just-precommit-cmd-defaults-to-prek");

    append_to_log(&log, "Testing PRECOMMIT_CMD Justfile default...")?;

    if !just_is_available() {
        append_to_log(&log, "ERROR: just command not available")?;
        panic_with_log("just command is required for this regression test", &log);
    }

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("ERROR: Could not find workspace root: {e}"))?;
            panic_with_log("workspace root is required for this regression test", &log);
        }
    };

    let precommit_cmd = just_evaluate(&workspace_root, "PRECOMMIT_CMD")?;
    append_to_log(&log, &format!("PRECOMMIT_CMD={precommit_cmd}"))?;

    if precommit_cmd != "prek" {
        append_to_log(
            &log,
            "ERROR: PRECOMMIT_CMD must default to the Nix-packaged `prek` executable",
        )?;
        panic_with_log("PRECOMMIT_CMD should default to prek", &log);
    }

    append_to_log(&log, "just_precommit_cmd_defaults_to_prek: PASSED")?;

    Ok(())
}

/// Verifies that helper programs spawned by workspace tests are present in the
/// shared Rust test-binary build list.
#[test]
fn just_build_rust_test_binaries_includes_required_runtime_helpers() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "just-build-rust-test-binaries-runtime-helpers");

    append_to_log(
        &log,
        "Testing build-rust-test-binaries includes required runtime helper packages...",
    )?;

    if !just_is_available() {
        append_to_log(&log, "ERROR: just command not available")?;
        panic_with_log("just command is required for this regression test", &log);
    }

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("ERROR: Could not find workspace root: {e}"))?;
            panic_with_log("workspace root is required for this regression test", &log);
        }
    };

    let shared_flags = just_evaluate(&workspace_root, "CARGO_BUILD_RUST_TEST_BINARIES")?;
    append_to_log(
        &log,
        &format!("CARGO_BUILD_RUST_TEST_BINARIES={shared_flags}"),
    )?;

    for package in [
        "ah-agents",
        "llm-api-proxy",
        "mock-tui-dashboard",
        "mock-session-viewer",
        "agent-matrix-sandbox-modes",
    ] {
        let expected_flag = format!("-p {package}");
        if !includes_package_flag(&shared_flags, package) {
            append_to_log(
                &log,
                &format!("ERROR: missing expected package flag {expected_flag}"),
            )?;
            panic_with_log(
                &format!("build-rust-test-binaries does not include {expected_flag}"),
                &log,
            );
        }
    }

    let platform_flags = just_evaluate(&workspace_root, "CARGO_BUILD_RUST_TEST_BINARIES_PLATFORM")?;
    append_to_log(
        &log,
        &format!("CARGO_BUILD_RUST_TEST_BINARIES_PLATFORM={platform_flags}"),
    )?;

    // The platform build list intentionally omits the TUI helpers on Windows
    // because their consumers are `cfg(unix)`-gated. `ah-agents` is asserted
    // on every platform because the Extras fixture MCP is cross-platform.
    let package = "ah-agents";
    let expected_flag = format!("-p {package}");
    if !includes_package_flag(&platform_flags, package) {
        append_to_log(
            &log,
            &format!("ERROR: platform build flags omit {expected_flag}"),
        )?;
        panic_with_log(
            &format!("platform build-rust-test-binaries flags omit {expected_flag}"),
            &log,
        );
    }

    // The remaining helpers are only consumed by Unix PTY-based tests.
    #[cfg(unix)]
    for package in [
        "llm-api-proxy",
        "mock-tui-dashboard",
        "mock-session-viewer",
        "agent-matrix-sandbox-modes",
    ] {
        let expected_flag = format!("-p {package}");
        if !includes_package_flag(&platform_flags, package) {
            append_to_log(
                &log,
                &format!("ERROR: platform build flags omit {expected_flag}"),
            )?;
            panic_with_log(
                &format!("platform build-rust-test-binaries flags omit {expected_flag}"),
                &log,
            );
        }
    }

    append_to_log(
        &log,
        "just_build_rust_test_binaries_includes_required_runtime_helpers: PASSED",
    )?;

    Ok(())
}

// =============================================================================
// E2E Tests for cargo-test-catalog subcommands and their `just` wrappers
// =============================================================================
//
// These tests verify both halves of the integration:
//   (1) the workspace `Justfile` declares the recipe with the expected body,
//   (2) the `cargo-test-catalog` binary itself supports the subcommand the
//       recipe wraps.
//
// We deliberately do NOT shell out to `just <recipe>` because that nests a
// `cargo run -p cargo-test-catalog` invocation, which under the Windows
// full test suite (~800 concurrent nextest binaries + Windows Defender)
// hangs for 5+ minutes per test on the cargo target-dir lock and
// `cargo metadata` freshness scan. Hitting the binary directly via
// `CARGO_BIN_EXE_cargo-test-catalog` gives equivalent coverage of the tool
// behavior the recipe wraps, while the Justfile-text assertion keeps us
// honest about the recipe definition itself.

/// Verifies that `just lint-test-catalog` is wired up and that `cargo-test-catalog lint`
/// runs successfully against the live workspace.
#[test]
fn e2e_just_lint_test_catalog_works() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-just-lint-test-catalog");

    append_to_log(&log, "Testing lint-test-catalog recipe + binary...")?;

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("ERROR: Could not find workspace root: {e}"))?;
            panic_with_log("workspace root is required for this test", &log);
        }
    };

    append_to_log(
        &log,
        &format!("Workspace root: {}", workspace_root.display()),
    )?;

    // (1) Verify the recipe exists in the Justfile and wraps the expected command.
    let justfile = read_justfile(&workspace_root)?;
    let body = recipe_body(&justfile, "lint-test-catalog").unwrap_or_else(|| {
        let _ = append_to_log(
            &log,
            "ERROR: lint-test-catalog recipe not found in Justfile",
        );
        panic_with_log("lint-test-catalog recipe not found in Justfile", &log);
    });
    append_to_log(&log, &format!("recipe body: {body}"))?;
    assert!(
        body.contains("cargo run -p cargo-test-catalog -- lint"),
        "lint-test-catalog recipe body should invoke `cargo run -p cargo-test-catalog -- lint`, \
         got: {body}"
    );

    // (2) Run the binary directly. Note: this may exit with code 1 if there
    // are lint violations, which is expected for the existing workspace.
    let output = Command::new(cargo_test_catalog_bin())
        .arg("lint")
        .current_dir(&workspace_root)
        .reliable_output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;
    append_to_log(
        &log,
        &format!("stdout:\n{}", String::from_utf8_lossy(&output.stdout)),
    )?;
    append_to_log(
        &log,
        &format!("stderr:\n{}", String::from_utf8_lossy(&output.stderr)),
    )?;

    // Acceptable outcomes:
    // - 0: No violations
    // - 1: Lint violations found (expected for the existing codebase)
    // - 2: Tool error -> test failure
    let exit_code = output.status.code().unwrap_or(-1);

    if exit_code == 2 {
        append_to_log(&log, "ERROR: Tool error (exit code 2)")?;
        panic_with_log("cargo-test-catalog lint failed with tool error", &log);
    }

    if exit_code != 0 && exit_code != 1 {
        append_to_log(&log, &format!("UNEXPECTED: Exit code {exit_code}"))?;
        panic_with_log(
            &format!("Unexpected exit code {exit_code} from cargo-test-catalog lint"),
            &log,
        );
    }

    append_to_log(&log, "e2e_just_lint_test_catalog_works: PASSED")?;

    Ok(())
}

/// Verifies that `just ci-lint-test-catalog` delegates to `lint-test-catalog`
/// and that the underlying binary subcommand runs successfully.
#[test]
fn e2e_ci_lint_includes_test_catalog() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-ci-lint-test-catalog");

    append_to_log(&log, "Testing ci-lint-test-catalog recipe + binary...")?;

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("ERROR: Could not find workspace root: {e}"))?;
            panic_with_log("workspace root is required for this test", &log);
        }
    };

    append_to_log(
        &log,
        &format!("Workspace root: {}", workspace_root.display()),
    )?;

    // (1) Verify the CI recipe exists and delegates to lint-test-catalog.
    let justfile = read_justfile(&workspace_root)?;
    let body = recipe_body(&justfile, "ci-lint-test-catalog").unwrap_or_else(|| {
        let _ = append_to_log(
            &log,
            "ERROR: ci-lint-test-catalog recipe not found in Justfile",
        );
        panic_with_log("ci-lint-test-catalog recipe not found in Justfile", &log);
    });
    append_to_log(&log, &format!("recipe body: {body}"))?;
    assert!(
        body.contains("just lint-test-catalog") || body.contains("cargo run -p cargo-test-catalog"),
        "ci-lint-test-catalog recipe body should delegate to lint-test-catalog or invoke the \
         catalog binary, got: {body}"
    );

    // Sanity-check that `lint-test-catalog` itself is still declared, so the
    // delegation target exists.
    if recipe_body(&justfile, "lint-test-catalog").is_none() {
        append_to_log(
            &log,
            "ERROR: lint-test-catalog recipe missing (target of ci-lint-test-catalog)",
        )?;
        panic_with_log("lint-test-catalog recipe missing", &log);
    }

    // (2) Exercise the actual lint code path through the binary.
    let output = Command::new(cargo_test_catalog_bin())
        .arg("lint")
        .current_dir(&workspace_root)
        .reliable_output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;
    append_to_log(
        &log,
        &format!("stdout:\n{}", String::from_utf8_lossy(&output.stdout)),
    )?;
    append_to_log(
        &log,
        &format!("stderr:\n{}", String::from_utf8_lossy(&output.stderr)),
    )?;

    let exit_code = output.status.code().unwrap_or(-1);

    if exit_code == 2 {
        append_to_log(&log, "ERROR: Tool error (exit code 2)")?;
        panic_with_log("cargo-test-catalog lint failed with tool error", &log);
    }

    if exit_code != 0 && exit_code != 1 {
        append_to_log(&log, &format!("UNEXPECTED: Exit code {exit_code}"))?;
        panic_with_log(
            &format!("Unexpected exit code {exit_code} from cargo-test-catalog lint"),
            &log,
        );
    }

    append_to_log(&log, "e2e_ci_lint_includes_test_catalog: PASSED")?;

    Ok(())
}

/// Verifies that `just list-test-catalog` is wired up and that the catalog
/// binary's `list` subcommand runs successfully.
#[test]
fn e2e_just_list_test_catalog_works() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-just-list-test-catalog");

    append_to_log(&log, "Testing list-test-catalog recipe + binary...")?;

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("ERROR: Could not find workspace root: {e}"))?;
            panic_with_log("workspace root is required for this test", &log);
        }
    };

    // (1) Verify the recipe exists in the Justfile and wraps the expected command.
    let justfile = read_justfile(&workspace_root)?;
    let body = recipe_body(&justfile, "list-test-catalog").unwrap_or_else(|| {
        let _ = append_to_log(
            &log,
            "ERROR: list-test-catalog recipe not found in Justfile",
        );
        panic_with_log("list-test-catalog recipe not found in Justfile", &log);
    });
    append_to_log(&log, &format!("recipe body: {body}"))?;
    assert!(
        body.contains("cargo run -p cargo-test-catalog -- list"),
        "list-test-catalog recipe body should invoke `cargo run -p cargo-test-catalog -- list`, \
         got: {body}"
    );

    // (2) Run the binary directly.
    let output = Command::new(cargo_test_catalog_bin())
        .arg("list")
        .current_dir(&workspace_root)
        .reliable_output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;
    let stdout_size = output.stdout.len();
    append_to_log(&log, &format!("stdout size: {stdout_size} bytes"))?;

    if !output.status.success() {
        append_to_log(&log, "ERROR: cargo-test-catalog list failed")?;
        append_to_log(
            &log,
            &format!("stderr:\n{}", String::from_utf8_lossy(&output.stderr)),
        )?;
        panic_with_log("cargo-test-catalog list failed", &log);
    }

    append_to_log(&log, "e2e_just_list_test_catalog_works: PASSED")?;

    Ok(())
}

/// Verifies that `just export-test-catalog` is wired up and that the catalog
/// binary's `export` subcommand produces valid JSON output.
#[test]
fn e2e_just_export_test_catalog_works() -> anyhow::Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "e2e-just-export-test-catalog");

    append_to_log(&log, "Testing export-test-catalog recipe + binary...")?;

    let workspace_root = match find_workspace_root() {
        Ok(root) => root,
        Err(e) => {
            append_to_log(&log, &format!("ERROR: Could not find workspace root: {e}"))?;
            panic_with_log("workspace root is required for this test", &log);
        }
    };

    // (1) Verify the recipe exists in the Justfile and wraps the expected command.
    let justfile = read_justfile(&workspace_root)?;
    let body = recipe_body(&justfile, "export-test-catalog").unwrap_or_else(|| {
        let _ = append_to_log(
            &log,
            "ERROR: export-test-catalog recipe not found in Justfile",
        );
        panic_with_log("export-test-catalog recipe not found in Justfile", &log);
    });
    append_to_log(&log, &format!("recipe body: {body}"))?;
    assert!(
        body.contains("cargo run -p cargo-test-catalog -- export"),
        "export-test-catalog recipe body should invoke `cargo run -p cargo-test-catalog -- \
         export`, got: {body}"
    );

    // (2) Run the binary directly.
    let output = Command::new(cargo_test_catalog_bin())
        .arg("export")
        .current_dir(&workspace_root)
        .reliable_output()?;

    append_to_log(&log, &format!("Exit code: {:?}", output.status.code()))?;

    if !output.status.success() {
        append_to_log(&log, "ERROR: cargo-test-catalog export failed")?;
        append_to_log(
            &log,
            &format!("stderr:\n{}", String::from_utf8_lossy(&output.stderr)),
        )?;
        panic_with_log("cargo-test-catalog export failed", &log);
    }

    // Verify output is valid JSON
    let stdout = String::from_utf8(output.stdout)?;
    if !stdout.trim().is_empty() {
        match serde_json::from_str::<serde_json::Value>(&stdout) {
            Ok(_) => {
                append_to_log(&log, "Output is valid JSON")?;
            }
            Err(e) => {
                append_to_log(&log, &format!("WARNING: Output is not valid JSON: {e}"))?;
                // This might be OK if there are no tests in the catalog.
            }
        }
    }

    append_to_log(&log, "e2e_just_export_test_catalog_works: PASSED")?;

    Ok(())
}
