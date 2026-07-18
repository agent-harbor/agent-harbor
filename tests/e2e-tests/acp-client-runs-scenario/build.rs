// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `println!` is the sanctioned way for a build script to emit cargo directives
// (`cargo:rerun-if-changed`, etc.); the workspace `disallowed_methods` lint that
// forbids stdout prints in production code does not apply here.
#![allow(clippy::disallowed_methods)]

//! Multi-Version-Agent-Compatibility M4 + M7 test-matrix generator.
//!
//! Reads `AH_INSTALLED_CLAUDE_CODE_VERSIONS` and `AH_INSTALLED_CODEX_VERSIONS`
//! at build time and emits one `#[tokio::test]` per installed version into
//! four generated files under `$OUT_DIR`:
//!
//! * `{claude_code,codex}_agreement_matrix.rs` — the M4 record-arm matrix,
//!   `include!`d by `session_file_ahr_agreement.rs`.
//! * `{claude_code,codex}_resume_matrix.rs` — the M7 resume-arm matrix,
//!   `include!`d by `resume_from_ahr_matrix.rs`.
//!
//! Both matrices resolve installed versions IDENTICALLY (env var → per-
//! version dirs → fallback); the only difference is which `super::run_*`
//! entry point the generated body dispatches to. Every discovery / render
//! helper is factored so both arms iterate the same list.
//!
//! When the corresponding env var is empty or unset (developers running
//! `cargo test` outside the DIY / Nix shell), each generator emits a single
//! `fallback` sub-test that runs against whatever binary `which::which`
//! resolves. See the M4 and M7 milestones in
//! `specs/Public/Multi-Version-Agent-Compatibility.milestones.org`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "src/install_version.rs"]
mod install_version;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_CLAUDE_CODE_VERSIONS");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_CODEX_VERSIONS");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_OPENCODE_VERSIONS");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_GOOSE_VERSIONS");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_GEMINI_VERSIONS");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_QWEN_VERSIONS");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_COPILOT_VERSIONS");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo"));

    // Resolve the version list ONCE per tool — both matrices reuse it so a
    // discrepancy between arms is impossible.
    let claude_code_installs = parse_installs("AH_INSTALLED_CLAUDE_CODE_VERSIONS", "claude-code");
    let codex_installs = parse_installs("AH_INSTALLED_CODEX_VERSIONS", "codex");
    let opencode_installs = parse_installs("AH_INSTALLED_OPENCODE_VERSIONS", "opencode");
    let goose_installs = parse_installs("AH_INSTALLED_GOOSE_VERSIONS", "goose");
    let gemini_installs = parse_installs("AH_INSTALLED_GEMINI_VERSIONS", "gemini");
    let qwen_installs = parse_installs("AH_INSTALLED_QWEN_VERSIONS", "qwen");
    let copilot_installs = parse_installs("AH_INSTALLED_COPILOT_VERSIONS", "copilot");

    // M4 record arm.
    write_matrix(
        &out_dir,
        "claude_code_agreement_matrix.rs",
        Matrix {
            tool_ident: "claude_code",
            env_var: "AH_INSTALLED_CLAUDE_CODE_VERSIONS",
            per_install_fn: "run_claude_code_agreement_for_install",
            fallback_fn: "run_claude_code_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_claude_code",
            installs: &claude_code_installs,
        },
    );

    write_matrix(
        &out_dir,
        "codex_agreement_matrix.rs",
        Matrix {
            tool_ident: "codex",
            env_var: "AH_INSTALLED_CODEX_VERSIONS",
            per_install_fn: "run_codex_agreement_for_install",
            fallback_fn: "run_codex_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_codex",
            installs: &codex_installs,
        },
    );

    write_matrix(
        &out_dir,
        "opencode_agreement_matrix.rs",
        Matrix {
            tool_ident: "opencode",
            env_var: "AH_INSTALLED_OPENCODE_VERSIONS",
            per_install_fn: "run_opencode_agreement_for_install",
            fallback_fn: "run_opencode_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_opencode",
            installs: &opencode_installs,
        },
    );

    write_matrix(
        &out_dir,
        "goose_agreement_matrix.rs",
        Matrix {
            tool_ident: "goose",
            env_var: "AH_INSTALLED_GOOSE_VERSIONS",
            per_install_fn: "run_goose_agreement_for_install",
            fallback_fn: "run_goose_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_goose",
            installs: &goose_installs,
        },
    );

    write_matrix(
        &out_dir,
        "gemini_agreement_matrix.rs",
        Matrix {
            tool_ident: "gemini",
            env_var: "AH_INSTALLED_GEMINI_VERSIONS",
            per_install_fn: "run_gemini_agreement_for_install",
            fallback_fn: "run_gemini_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_gemini",
            installs: &gemini_installs,
        },
    );

    write_matrix(
        &out_dir,
        "qwen_agreement_matrix.rs",
        Matrix {
            tool_ident: "qwen",
            env_var: "AH_INSTALLED_QWEN_VERSIONS",
            per_install_fn: "run_qwen_agreement_for_install",
            fallback_fn: "run_qwen_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_qwen",
            installs: &qwen_installs,
        },
    );

    write_matrix(
        &out_dir,
        "copilot_agreement_matrix.rs",
        Matrix {
            tool_ident: "copilot",
            env_var: "AH_INSTALLED_COPILOT_VERSIONS",
            per_install_fn: "run_copilot_agreement_for_install",
            fallback_fn: "run_copilot_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_copilot",
            installs: &copilot_installs,
        },
    );

    // M7 resume arm — same discovery, different test bodies.
    write_matrix(
        &out_dir,
        "claude_code_resume_matrix.rs",
        Matrix {
            tool_ident: "claude_code",
            env_var: "AH_INSTALLED_CLAUDE_CODE_VERSIONS",
            per_install_fn: "run_resume_from_ahr_claude_code_for_install",
            fallback_fn: "run_resume_from_ahr_claude_code_via_which",
            top_level_test_prefix: "resume_from_ahr_claude_code",
            installs: &claude_code_installs,
        },
    );

    write_matrix(
        &out_dir,
        "codex_resume_matrix.rs",
        Matrix {
            tool_ident: "codex",
            env_var: "AH_INSTALLED_CODEX_VERSIONS",
            per_install_fn: "run_resume_from_ahr_codex_for_install",
            fallback_fn: "run_resume_from_ahr_codex_via_which",
            top_level_test_prefix: "resume_from_ahr_codex",
            installs: &codex_installs,
        },
    );
}

/// A single installed agent version discovered via the corresponding
/// `AH_INSTALLED_*_VERSIONS` env var. Each entry is a semicolon-separated
/// absolute path. Nix store prefixes are stripped before deriving the archive
/// version key; non-Nix layouts use the final path component directly.
struct Install {
    version: String,
    install_dir: String,
}

/// Shape of one generated matrix — the record and resume arms differ only in
/// the four `*_fn` / `*_prefix` fields.
struct Matrix<'a> {
    /// Human-readable tool identifier used in generated comments
    /// (`claude_code`, `codex`).
    tool_ident: &'a str,
    /// Name of the env var whose absence triggers the fallback branch.
    env_var: &'a str,
    /// Fully-qualified `super::` helper the per-install sub-test calls.
    per_install_fn: &'a str,
    /// Fully-qualified `super::` helper the `fallback` sub-test calls when
    /// `env_var` is unset at build time.
    fallback_fn: &'a str,
    /// The top-level test group name — used only in doc comments so the
    /// generated file matches the nextest output the reader is looking for.
    top_level_test_prefix: &'a str,
    /// Discovered per-version install directories.
    installs: &'a [Install],
}

fn write_matrix(out_dir: &Path, file_name: &str, matrix: Matrix<'_>) {
    fs::write(out_dir.join(file_name), render_matrix(&matrix))
        .unwrap_or_else(|err| panic!("write {file_name}: {err}"));
}

fn parse_installs(env_var: &str, tool_slug: &str) -> Vec<Install> {
    let raw = env::var(env_var).unwrap_or_default();
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|dir| {
            let path = Path::new(dir);
            let version = install_version::version_from_install_dir(path, tool_slug)?;
            Some(Install {
                version,
                install_dir: dir.to_string(),
            })
        })
        .collect()
}

fn render_matrix(matrix: &Matrix<'_>) -> String {
    let mut out = String::new();
    out.push_str("// Auto-generated by build.rs — do NOT edit by hand.\n");
    out.push_str("// Source: tests/e2e-tests/acp-client-runs-scenario/build.rs\n\n");

    if matrix.installs.is_empty() {
        out.push_str(&format!(
            "/// {env_var} was empty or unset at build time. Fall back to the pre-M4/M7\n\
             /// behaviour of resolving the agent binary via `which::which` and\n\
             /// record the degraded matrix state in the CI skip tracker. This\n\
             /// preserves the {top_level} entry point so nextest can still list\n\
             /// a single sub-test even outside the DIY / Nix shell.\n\
             #[tokio::test(flavor = \"multi_thread\")]\n\
             async fn fallback() -> anyhow::Result<()> {{\n    \
                 super::{fallback_fn}(\"{env_var}\").await\n\
             }}\n",
            env_var = matrix.env_var,
            fallback_fn = matrix.fallback_fn,
            top_level = matrix.top_level_test_prefix,
        ));
        return out;
    }

    for install in matrix.installs {
        let sanitized = sanitize_version_identifier(&install.version);
        out.push_str(&format!(
            "/// {tool_ident} {ver} discovered via {env_var} = {dir}\n\
             #[tokio::test(flavor = \"multi_thread\")]\n\
             async fn v{sanitized}() -> anyhow::Result<()> {{\n    \
                 super::{per_install_fn}(\n        \
                     \"{ver}\",\n        \
                     r#\"{dir}\"#,\n    \
                 ).await\n\
             }}\n\n",
            tool_ident = matrix.tool_ident,
            ver = install.version,
            dir = install.install_dir,
            env_var = matrix.env_var,
            per_install_fn = matrix.per_install_fn,
            sanitized = sanitized,
        ));
    }

    out
}

/// Turn `"2.1.143"` into `"2_1_143"` and `"v0.16.1-acp"` into `"0_16_1_acp"`
/// so the version can be spliced into a Rust identifier.
fn sanitize_version_identifier(version: &str) -> String {
    let stripped = version.strip_prefix('v').unwrap_or(version);
    let mut out = String::with_capacity(stripped.len());
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}
