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
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_AMP_VERSIONS");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_CURSOR_VERSIONS");
    println!("cargo:rerun-if-env-changed=AH_INSTALLED_GROK_VERSIONS");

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
    let amp_installs = parse_installs("AH_INSTALLED_AMP_VERSIONS", "amp");
    let cursor_installs = parse_installs("AH_INSTALLED_CURSOR_VERSIONS", "cursor");
    let grok_installs = parse_installs("AH_INSTALLED_GROK_VERSIONS", "grok");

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

    // amp (Sourcegraph Amp) record arm. amp is a non-ACP agent tracked with a
    // cadence-capped npm window; it uses the ScenarioExpectation agreement basis
    // via the proxy→AHR tool-event bridge (like copilot/gemini/qwen). One
    // sub-test per installed version (AH_INSTALLED_AMP_VERSIONS), pinned via
    // AH_AMP_BINARY, or a single `which::which("amp")` fallback.
    write_matrix(
        &out_dir,
        "amp_agreement_matrix.rs",
        Matrix {
            tool_ident: "amp",
            env_var: "AH_INSTALLED_AMP_VERSIONS",
            per_install_fn: "run_amp_agreement_for_install",
            fallback_fn: "run_amp_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_amp",
            installs: &amp_installs,
        },
    );

    // Static-Binary-Command-Interception — cursor (Cursor CLI / cursor-agent)
    // record arm. Cursor is a non-ACP native agent that speaks Cursor's own
    // Connect/protobuf `agent.v1.AgentService/RunSSE` wire (NOT an
    // OpenAI/Anthropic HTTP surface), so it cannot be reached by a base-URL
    // override. Its mock reachability is the transparent connect-redirect MITM
    // (`AH_REQUEST_CAPTURE` engaged on the REST direct-launcher path), and its
    // agreement is asserted on the ScenarioExpectation basis via the proxy→AHR
    // tool-event bridge (the `cursor_proto` mock broadcasts each served
    // AgentService Write onto the notification socket). One sub-test per
    // installed version (AH_INSTALLED_CURSOR_VERSIONS), pinned via
    // AH_CURSOR_BINARY, or a single `which::which("cursor-agent")` fallback.
    write_matrix(
        &out_dir,
        "cursor_agreement_matrix.rs",
        Matrix {
            tool_ident: "cursor",
            env_var: "AH_INSTALLED_CURSOR_VERSIONS",
            per_install_fn: "run_cursor_agreement_for_install",
            fallback_fn: "run_cursor_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_cursor",
            installs: &cursor_installs,
        },
    );

    // Static-Binary-Command-Interception / Agent-Test-Matrix-Completion — grok
    // record arm. Grok has a recoverable native session-event file
    // (chat_history.jsonl), so it uses the NativeFile agreement basis like
    // opencode/goose. One sub-test per installed version (AH_INSTALLED_GROK_VERSIONS),
    // pinned via AH_GROK_BINARY, or a single `which::which("grok")` fallback.
    write_matrix(
        &out_dir,
        "grok_agreement_matrix.rs",
        Matrix {
            tool_ident: "grok",
            env_var: "AH_INSTALLED_GROK_VERSIONS",
            per_install_fn: "run_grok_agreement_for_install",
            fallback_fn: "run_grok_agreement_via_which",
            top_level_test_prefix: "session_file_agreement_grok",
            installs: &grok_installs,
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

    // Agent-Session-Scheme-Support SW1 — goose resume arm. Goose synthesizes a
    // native SQLite `sessions.db` from an AHR via `GooseSessionWriter` and a real
    // goose binary resumes from it (one sub-test per installed version, mirroring
    // the claude/codex resume arms).
    write_matrix(
        &out_dir,
        "goose_resume_matrix.rs",
        Matrix {
            tool_ident: "goose",
            env_var: "AH_INSTALLED_GOOSE_VERSIONS",
            per_install_fn: "run_resume_from_ahr_goose_for_install",
            fallback_fn: "run_resume_from_ahr_goose_via_which",
            top_level_test_prefix: "resume_from_ahr_goose",
            installs: &goose_installs,
        },
    );

    // Agent-Session-Scheme-Support SW2 — opencode resume arm. OpenCode
    // synthesizes a native SQLite `opencode.db` from an AHR via
    // `OpenCodeSessionWriter` (schema-templated off the exact installed binary)
    // and a real opencode binary resumes from it (one sub-test per installed
    // version, mirroring the goose/claude/codex resume arms).
    write_matrix(
        &out_dir,
        "opencode_resume_matrix.rs",
        Matrix {
            tool_ident: "opencode",
            env_var: "AH_INSTALLED_OPENCODE_VERSIONS",
            per_install_fn: "run_resume_from_ahr_opencode_for_install",
            fallback_fn: "run_resume_from_ahr_opencode_via_which",
            top_level_test_prefix: "resume_from_ahr_opencode",
            installs: &opencode_installs,
        },
    );

    // Agent-Session-Scheme-Support SW3 — gemini resume arm. Gemini synthesizes a
    // native auto-session (`ConversationRecord` JSONL) from an AHR via
    // `GeminiSessionWriter` and a real gemini binary resumes from it
    // non-interactively via `--resume <session-id>` after registering the
    // project-scoped chats directory (one sub-test per installed version,
    // mirroring the goose/opencode resume arms). Replaces the M8
    // `resume_from_ahr_gemini_gap`.
    write_matrix(
        &out_dir,
        "gemini_resume_matrix.rs",
        Matrix {
            tool_ident: "gemini",
            env_var: "AH_INSTALLED_GEMINI_VERSIONS",
            per_install_fn: "run_resume_from_ahr_gemini_for_install",
            fallback_fn: "run_resume_from_ahr_gemini_via_which",
            top_level_test_prefix: "resume_from_ahr_gemini",
            installs: &gemini_installs,
        },
    );

    // Agent-Session-Scheme-Support SW4 — qwen resume arm. STEP-0 empirically
    // found qwen (a Gemini CLI fork) DIVERGED from gemini: it persists a
    // claude-code-style parentUuid JSONL at
    // `~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl` and resumes BY
    // SESSION ID via `qwen -r <sessionId>` (NOT gemini's `--session-file`).
    // `QwenSessionWriter` synthesizes that record log from an AHR and a real qwen
    // binary resumes from it (one sub-test per installed version, mirroring the
    // goose/opencode/gemini resume arms). Replaces the M8
    // `resume_from_ahr_qwen_gap`.
    write_matrix(
        &out_dir,
        "qwen_resume_matrix.rs",
        Matrix {
            tool_ident: "qwen",
            env_var: "AH_INSTALLED_QWEN_VERSIONS",
            per_install_fn: "run_resume_from_ahr_qwen_for_install",
            fallback_fn: "run_resume_from_ahr_qwen_via_which",
            top_level_test_prefix: "resume_from_ahr_qwen",
            installs: &qwen_installs,
        },
    );

    // Agent-Test-Matrix-Completion M8 — native-TUI question matrix, LATEST
    // installed version only. Unlike the record/resume arms (one sub-test per
    // version), the native-TUI arm is expensive (real agent under a PTY), so it
    // covers only the newest installed version of each agent it applies to. Each
    // generated sub-test resolves the newest install (by semver) and drives the
    // native-TUI question round-trip pinned to that exact binary. When the env
    // var is unset it falls back to `which::which` (recorded as a soft ci_skip
    // note, like the record/resume fallbacks). Agents without a structured
    // native-TUI question surface record an explicit applicability gap in the
    // test body — never a silent skip.
    for (slug, env_var, installs) in [
        ("gemini", "AH_INSTALLED_GEMINI_VERSIONS", &gemini_installs),
        ("qwen", "AH_INSTALLED_QWEN_VERSIONS", &qwen_installs),
        ("goose", "AH_INSTALLED_GOOSE_VERSIONS", &goose_installs),
        (
            "opencode",
            "AH_INSTALLED_OPENCODE_VERSIONS",
            &opencode_installs,
        ),
        (
            "copilot",
            "AH_INSTALLED_COPILOT_VERSIONS",
            &copilot_installs,
        ),
    ] {
        write_native_tui_matrix(
            &out_dir,
            &format!("{slug}_native_tui_matrix.rs"),
            NativeTuiMatrix {
                agent_slug: slug,
                env_var,
                installs,
            },
        );
    }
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

/// Shape of one generated native-TUI latest-version matrix (M8). Unlike
/// [`Matrix`], only the NEWEST install (by semver) is emitted.
struct NativeTuiMatrix<'a> {
    /// Archive/agent slug (`gemini`, `qwen`, `goose`, `opencode`, `copilot`).
    agent_slug: &'a str,
    /// Env var whose absence triggers the `which::which` fallback branch.
    env_var: &'a str,
    /// Discovered per-version install directories.
    installs: &'a [Install],
}

fn write_native_tui_matrix(out_dir: &Path, file_name: &str, matrix: NativeTuiMatrix<'_>) {
    fs::write(out_dir.join(file_name), render_native_tui_matrix(&matrix))
        .unwrap_or_else(|err| panic!("write {file_name}: {err}"));
}

/// Render a native-TUI latest-version matrix: a single `v<latest>` sub-test
/// pinned to the newest installed binary, or a `fallback` sub-test resolving the
/// binary via `which::which` when the env var is unset at build time.
fn render_native_tui_matrix(matrix: &NativeTuiMatrix<'_>) -> String {
    let mut out = String::new();
    out.push_str("// Auto-generated by build.rs — do NOT edit by hand.\n");
    out.push_str("// Source: tests/e2e-tests/acp-client-runs-scenario/build.rs\n\n");

    match latest_install(matrix.installs) {
        Some(install) => {
            let sanitized = sanitize_version_identifier(&install.version);
            out.push_str(&format!(
                "/// {slug} {ver} (newest of {count} installed) discovered via {env_var} = {dir}\n\
                 #[tokio::test(flavor = \"multi_thread\")]\n\
                 async fn v{sanitized}() -> anyhow::Result<()> {{\n    \
                     super::run_native_tui_question_latest_for_install(\n        \
                         \"{slug}\",\n        \
                         \"{ver}\",\n        \
                         r#\"{dir}\"#,\n    \
                     ).await\n\
                 }}\n",
                slug = matrix.agent_slug,
                ver = install.version,
                count = matrix.installs.len(),
                dir = install.install_dir,
                env_var = matrix.env_var,
                sanitized = sanitized,
            ));
        }
        None => {
            out.push_str(&format!(
                "/// {env_var} was empty or unset at build time. Fall back to the\n\
                 /// `which::which(\"{slug}\")` binary and record the degraded matrix\n\
                 /// state in the CI skip tracker (mirrors the record/resume arms).\n\
                 #[tokio::test(flavor = \"multi_thread\")]\n\
                 async fn fallback() -> anyhow::Result<()> {{\n    \
                     super::run_native_tui_question_latest_via_which(\"{env_var}\", \"{slug}\").await\n\
                 }}\n",
                env_var = matrix.env_var,
                slug = matrix.agent_slug,
            ));
        }
    }

    out
}

/// Pick the newest install by semver. Compares dotted numeric cores
/// (`0.50.0` > `0.43.0`), ignoring any `-pre`/`+build` suffix; ties or
/// non-numeric versions fall back to a lexical comparison so selection is always
/// deterministic.
fn latest_install(installs: &[Install]) -> Option<&Install> {
    installs.iter().max_by(|a, b| {
        version_sort_key(&a.version)
            .cmp(&version_sort_key(&b.version))
            .then_with(|| a.version.cmp(&b.version))
    })
}

/// Numeric sort key for a version string: the dotted components of the core
/// (before any `-`/`+`), each parsed as a `u64` (unparseable components sort as
/// 0). `"v0.50.0"` -> `[0, 50, 0]`.
fn version_sort_key(version: &str) -> Vec<u64> {
    let core = version.strip_prefix('v').unwrap_or(version);
    let core = core.split(['-', '+']).next().unwrap_or(core);
    core.split('.').map(|part| part.parse::<u64>().unwrap_or(0)).collect()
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
