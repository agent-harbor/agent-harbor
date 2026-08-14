// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah exec` — run a workflow script on the Generalized Workflow Engine.
//!
//! A *workflow* is a small TypeScript router compiled to
//! `ah-lib/dist/workflows/<name>.js`. It parses the user-facing flags and then
//! prints control directives on stdout which this command interprets:
//!
//! | Directive                | Effect                                              |
//! |--------------------------|-----------------------------------------------------|
//! | `@run-script <cmd>`      | Run `<cmd>` to completion, streaming its stdout      |
//! | `@spawn-script <cmd>`    | Start `<cmd>` in the background and keep going       |
//! | `@dry-run-prompt [mark]` | Begin a verbatim prompt block (optionally re-marked) |
//! | `@end-dry-run-prompt`    | End the verbatim prompt block                        |
//!
//! Every other line is forwarded to stdout unchanged.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use ah_domain_types::NodejsInterpreter;
use anyhow::{Context, Result};
use clap::Args;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::rest_cli::RestTargetArgs;

/// Maximum `@run-script` nesting depth. A workflow yielding to a loop script
/// that itself yields once more is legitimate; deeper than that is a cycle.
const MAX_RUN_SCRIPT_DEPTH: usize = 8;

/// Execute a workflow script using the Generalized Workflow Engine
#[derive(Args, Clone)]
pub struct ExecArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// The workflow to execute — either a bare name resolved under
    /// `ah-lib/dist/workflows/<name>.js`, or an explicit path to a script.
    #[arg()]
    pub workflow: String,

    /// Arguments to pass to the workflow script
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,

    /// Run without a REST daemon.
    ///
    /// Almost every workflow needs one: both halves of the SDK — spawning
    /// sub-sessions and asking providers through `POST /api/v1/ask` — are REST
    /// calls. The exception is a workflow that only *renders* what it would
    /// send (`--dry-run`); making that wait on a daemon it never calls turned a
    /// sub-second preview into a two-minute timeout.
    #[arg(long)]
    pub no_daemon: bool,
}

impl ExecArgs {
    /// Build an invocation that talks to the orchestration SDK.
    pub fn for_workflow(workflow: &str, args: Vec<String>) -> Self {
        Self {
            rest: Default::default(),
            workflow: workflow.to_string(),
            args,
            no_daemon: false,
        }
    }

    /// Build an invocation for a workflow that will not reach the SDK — a
    /// `--dry-run` that renders a prompt and exits.
    pub fn without_daemon(workflow: &str, args: Vec<String>) -> Self {
        Self {
            no_daemon: true,
            ..Self::for_workflow(workflow, args)
        }
    }
}

/// Everything a spawned script needs: where to find the interpreter, which
/// server to talk to, and which roots relative script paths resolve against.
struct ExecContext {
    node_path: PathBuf,
    node_env: Vec<(String, String)>,
    api_url: String,
    sdk_url: String,
    auth_token: String,
    /// Roots tried, in order, for a relative script path.
    script_roots: Vec<PathBuf>,
    /// The `ah-lib` directory the compiled workflows were resolved from, passed
    /// to scripts as `AH_LIB_DIR`.
    ah_lib_root: Option<PathBuf>,
    /// The `--ah-lib-overlay` directory, passed as `AH_LIB_OVERLAY_DIR` so a
    /// loop script resolves prompt templates through the same overlay → base
    /// order the Rust `AhLib` loader uses.
    ah_lib_overlay: Option<PathBuf>,
    /// This very `ah` executable, passed as `AH_BIN`.
    ah_bin: Option<PathBuf>,
}

impl ExecContext {
    /// Resolve a script path emitted by a workflow directive.
    ///
    /// Absolute paths and paths that exist relative to the process CWD are used
    /// as-is; otherwise each root is tried in turn. An unresolvable path is
    /// returned joined to the first root so the spawn failure names a concrete
    /// location rather than a bare relative string.
    fn resolve_script(&self, spec: &str) -> PathBuf {
        let raw = Path::new(spec);
        if raw.is_absolute() || raw.exists() {
            return raw.to_path_buf();
        }
        for root in &self.script_roots {
            let candidate = root.join(raw);
            if candidate.exists() {
                return candidate;
            }
        }
        self.script_roots
            .first()
            .map(|r| r.join(raw))
            .unwrap_or_else(|| raw.to_path_buf())
    }

    /// Build a `node <script> <args...>` command carrying the server env.
    fn node_command(&self, script: &Path, args: &[String]) -> Command {
        let mut cmd = Command::new(&self.node_path);
        cmd.envs(self.node_env.iter().map(|(k, v)| (k, v)));
        if !self.api_url.is_empty() {
            cmd.env("AH_REST_BASE_URL", &self.api_url);
        }
        if !self.sdk_url.is_empty() {
            cmd.env("AH_SDK_BASE_URL", &self.sdk_url);
        }
        if !self.auth_token.is_empty() {
            // `AH_API_KEY` is what the REST client wrapper reads; the
            // TaskOrchestrationSDK wrapper reads `AH_SDK_TOKEN` (see
            // `specs/Public/Task-Orchestration-SDK.md` §Language wrappers) and
            // refuses to construct without it. Loop scripts use both, so export
            // both — this is the local, fully-trusted context in which the spec
            // permits a raw bearer.
            cmd.env("AH_API_KEY", &self.auth_token);
            cmd.env("AH_SDK_TOKEN", &self.auth_token);
        }
        // The ah-lib asset roots the loop scripts resolve playbooks and prompt
        // templates against, so they neither depend on the process CWD nor
        // silently ignore an operator's `--ah-lib` / `--ah-lib-overlay`.
        if let Some(root) = &self.ah_lib_root {
            cmd.env("AH_LIB_DIR", root);
        }
        if let Some(overlay) = &self.ah_lib_overlay {
            cmd.env("AH_LIB_OVERLAY_DIR", overlay);
        }
        // Loops drive the mechanical steps through `ah` sub-tools. Point them
        // at THIS binary rather than whatever `ah` is on PATH: a loop launched
        // by a freshly-built `ah` must not silently shell out to an older
        // installed one.
        if let Some(bin) = &self.ah_bin {
            cmd.env("AH_BIN", bin);
        }
        cmd.arg(script).args(args);
        cmd
    }

    fn spawn_streaming(&self, script: &Path, args: &[String]) -> Result<Child> {
        self.node_command(script, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("Failed to spawn script {}", script.display()))
    }
}

/// Split a directive's command line into a script path and its arguments,
/// honouring the quoting the workflow routers emit for free-form text
/// (`"a goal with spaces"`, with `\"` for an embedded quote).
///
/// A backslash is only an escape *inside* double quotes, so Windows paths
/// written bare on the line survive intact.
fn split_command_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if has_token {
                    out.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            '\'' => {
                has_token = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    current.push(c);
                }
            }
            '"' => {
                has_token = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.peek() {
                            // Only `\"` and `\\` are escapes; anything else
                            // keeps the backslash so paths stay literal.
                            Some('"') | Some('\\') => {
                                current.push(chars.next().expect("peeked"));
                            }
                            _ => current.push('\\'),
                        },
                        c => current.push(c),
                    }
                }
            }
            c => {
                has_token = true;
                current.push(c);
            }
        }
    }

    if has_token {
        out.push(current);
    }
    out
}

/// Render the banner for a `@dry-run-prompt` / `@end-dry-run-prompt` directive:
/// the trailing text on the line replaces the default marker when present.
fn print_marker(rest: &str, default: &str) {
    let custom = rest.trim();
    if custom.is_empty() {
        println!("{default}");
    } else {
        println!("{custom}");
    }
}

/// Stream a child's stdout, interpreting workflow directives as they arrive.
fn pump(child: &mut Child, ctx: &ExecContext, depth: usize) -> Result<()> {
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => return Ok(()),
    };

    let mut in_dry_run_prompt = false;
    for line in BufReader::new(stdout).lines() {
        let line = line?;

        if let Some(rest) = line.strip_prefix("@dry-run-prompt") {
            in_dry_run_prompt = true;
            print_marker(rest, "---- BEGIN AGENTIC DRIVER PROMPT ----");
        } else if let Some(rest) = line.strip_prefix("@end-dry-run-prompt") {
            in_dry_run_prompt = false;
            print_marker(rest, "---- END AGENTIC DRIVER PROMPT ----");
        } else if in_dry_run_prompt {
            // Verbatim: a prompt body may itself contain `@`-prefixed lines.
            println!("{line}");
        } else if let Some(rest) = line.strip_prefix("@run-script ") {
            run_nested(rest, ctx, depth, /* wait */ true)?;
        } else if let Some(rest) = line.strip_prefix("@spawn-script ") {
            run_nested(rest, ctx, depth, /* wait */ false)?;
        } else {
            println!("{line}");
        }
    }

    Ok(())
}

/// Handle a `@run-script` / `@spawn-script` directive body.
fn run_nested(directive: &str, ctx: &ExecContext, depth: usize, wait: bool) -> Result<()> {
    if depth >= MAX_RUN_SCRIPT_DEPTH {
        anyhow::bail!(
            "workflow script nesting exceeded {MAX_RUN_SCRIPT_DEPTH} levels at: {directive}"
        );
    }

    let mut parts = split_command_line(directive).into_iter();
    let Some(script) = parts.next() else {
        anyhow::bail!("empty script directive: {directive}");
    };
    let args: Vec<String> = parts.collect();
    let script_path = ctx.resolve_script(&script);

    if !wait {
        println!("--> Spawning concurrent script: {}", script_path.display());
        ctx.node_command(&script_path, &args).spawn().with_context(|| {
            format!(
                "Failed to spawn background script {}",
                script_path.display()
            )
        })?;
        return Ok(());
    }

    println!(
        "--> Yielding control to rigid script: {}",
        script_path.display()
    );
    let mut child = ctx.spawn_streaming(&script_path, &args)?;
    pump(&mut child, ctx, depth + 1)?;
    let status = child.wait()?;
    if !status.success() {
        anyhow::bail!(
            "script {} failed with status {}",
            script_path.display(),
            status
        );
    }
    Ok(())
}

impl ExecArgs {
    pub async fn run(
        &self,
        repo_root: &std::path::Path,
        config: &crate::config::Config,
        ah_lib: &ah_lib_loader::AhLib,
    ) -> Result<()> {
        // Roots a relative script path may live under: an explicit `--ah-lib`
        // base first, then the caller's repo, then the development checkout
        // this binary was built from.
        let dev_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut script_roots = Vec::new();
        if let Some(base) = ah_lib.base_path() {
            // `--ah-lib` names the ah-lib directory itself, so its parent is
            // the root the `ah-lib/...` relative paths are joined to.
            if let Some(parent) = base.parent() {
                script_roots.push(parent.to_path_buf());
            }
        }
        script_roots.push(repo_root.to_path_buf());
        script_roots.push(dev_root);

        let mut script_path = PathBuf::new();
        let mut ah_lib_root = ah_lib.base_path().map(Path::to_path_buf);
        for root in &script_roots {
            let candidate =
                root.join("ah-lib").join("dist/workflows").join(format!("{}.js", self.workflow));
            if candidate.exists() {
                script_path = candidate;
                ah_lib_root.get_or_insert_with(|| root.join("ah-lib"));
                break;
            }
        }
        if script_path.as_os_str().is_empty() {
            // Not a known workflow name — treat the argument as a script path.
            let direct = Path::new(&self.workflow);
            if !direct.exists() {
                anyhow::bail!(
                    "No workflow named '{}' under ah-lib/dist/workflows and no such script \
                     path.\n\nRun `just build-loop-driver` to compile the workflow scripts.",
                    self.workflow
                );
            }
            script_path = direct.to_path_buf();
        }

        let node_cmd =
            ah_core::nodejs_interpreter::find_nodejs_interpreter(&NodejsInterpreter::Auto)
                .context("Failed to resolve NodeJS interpreter")?;

        // Stand up a daemon unless the workflow will not reach the SDK. Both
        // halves of the SDK are REST calls — spawning sub-sessions AND asking
        // providers through `POST /api/v1/ask` — so a pipeline that generates
        // anything needs one. Only a `--dry-run` that renders a prompt and
        // exits can skip it; making that wait turned a sub-second preview into
        // a two-minute timeout.
        let (api_url, sdk_url, auth_token) = if self.no_daemon {
            (String::new(), String::new(), String::new())
        } else {
            let target = self.rest.client_or_start_local_daemon(config).await?;
            let base_url = target.base_url();

            let mut sdk_url = base_url.clone();
            if !sdk_url.path().ends_with("/api/v1/") && !sdk_url.path().ends_with("/api/v1") {
                sdk_url = sdk_url.join("api/v1").context("Failed to derive the SDK base URL")?;
            }

            let auth_token = match &target.rest_client().auth().method {
                ah_rest_client::AuthMethod::ApiKey(token) => token.clone(),
                ah_rest_client::AuthMethod::Bearer(token) => token.clone(),
                ah_rest_client::AuthMethod::None => String::new(),
            };
            (base_url.to_string(), sdk_url.to_string(), auth_token)
        };

        let ctx = ExecContext {
            node_path: node_cmd.path,
            node_env: node_cmd.env_vars,
            api_url,
            sdk_url,
            auth_token,
            script_roots,
            ah_lib_root,
            ah_lib_overlay: ah_lib.overlay_path().map(Path::to_path_buf),
            ah_bin: std::env::current_exe().ok(),
        };

        let mut child = ctx.spawn_streaming(&script_path, &self.args)?;
        pump(&mut child, &ctx, 0)?;

        let status = child.wait()?;
        if !status.success() {
            anyhow::bail!("Workflow script failed with status {}", status);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::split_command_line;

    #[test]
    fn quoted_text_survives_as_one_argument() {
        let parts =
            split_command_line(r#"ah-lib/dist/loops/rigid/spec-new.js --quick "Build a task app""#);
        assert_eq!(
            parts,
            vec![
                "ah-lib/dist/loops/rigid/spec-new.js",
                "--quick",
                "Build a task app",
            ]
        );
    }

    #[test]
    fn escaped_quote_is_unescaped_inside_the_argument() {
        let parts = split_command_line(r#"s.js "a \"quoted\" goal""#);
        assert_eq!(parts, vec!["s.js", r#"a "quoted" goal"#]);
    }

    #[test]
    fn backslashes_outside_quotes_stay_literal() {
        let parts = split_command_line(r"C:\tools\node\script.js --file=C:\plans\p.org");
        assert_eq!(
            parts,
            vec![r"C:\tools\node\script.js", r"--file=C:\plans\p.org"]
        );
    }

    #[test]
    fn single_quotes_are_literal() {
        let parts = split_command_line("s.js 'a b' c");
        assert_eq!(parts, vec!["s.js", "a b", "c"]);
    }

    #[test]
    fn empty_line_yields_no_tokens() {
        assert!(split_command_line("   ").is_empty());
    }
}
