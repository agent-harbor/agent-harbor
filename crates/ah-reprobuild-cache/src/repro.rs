// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `repro` commands the cache backend runs, and the documents they
//! print.
//!
//! The backend never computes a Reprobuild key and never parses a build
//! file: what a project's actions are, what keys them and why two keys
//! differ is `repro`'s answer, read from its documents
//! (`reprobuild-pm/spec/CLI/cache.md`):
//!
//! | Need | Command | Document |
//! |------|---------|----------|
//! | can a project's builds be served to another checkout | `repro cache sharing <project> --json` | `reprobuild.cache-sharing.v1` |
//! | the portable key of one action and what it is made of | `repro cache key <project>#<action> --json` | `reprobuild.action-key.v1` |
//! | why two actions' keys differ | `repro cache explain <a> <b> --json` | `reprobuild.key-explanation.v1` |
//! | build a project, learning its actions and their outputs | `repro build --write-report=<file>` | the build report |
//!
//! Every command runs with argv only (no shell), no terminal prompts, a
//! store root and an action cache the backend owns, and no remote binary
//! cache: reuse comes from what the backend's own store holds, and nothing
//! is published anywhere.

use ah_process_output::ReliableOutput;
use ah_reprobuild_materializer::repro::REDIRECTING_VARIABLES;
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The schema of `repro cache sharing --json`.
pub const SHARING_SCHEMA: &str = "reprobuild.cache-sharing.v1";
/// The schema of `repro cache key --json`.
pub const KEY_SCHEMA: &str = "reprobuild.action-key.v1";
/// The schema of `repro cache explain --json`.
pub const EXPLANATION_SCHEMA: &str = "reprobuild.key-explanation.v1";

/// The first Reprobuild release with `repro cache key`, `explain` and
/// `sharing` (RBC4 and RBC5 of the Reprobuild cache-sharing campaign),
/// named in the diagnostic of a `repro` too old to know them.
pub const MINIMUM_REPRO: (u64, u64, u64) = (0, 2, 29);

/// How a project's builds can be shared with another checkout
/// (`reprobuild.cache-sharing.v1`, `sharing`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sharing {
    /// At least one action can be served to another checkout on its own.
    PerLibrary,
    /// The selection is one cacheable action, and it can be served.
    PerBuild,
    /// Nothing the project builds can be served to another checkout.
    None,
}

impl Sharing {
    /// The document's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Sharing::PerLibrary => "per-library",
            Sharing::PerBuild => "per-build",
            Sharing::None => "none",
        }
    }
}

/// One action of a sharing report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionSharing {
    /// The action's id.
    pub id: String,
    /// Whether it can be served to another checkout.
    pub shareable: bool,
    /// The first condition that fails, when it cannot.
    pub reason: String,
}

/// `repro cache sharing`'s answer for a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharingReport {
    /// The project's verdict.
    pub sharing: Sharing,
    /// Every action of the selection's closure.
    pub actions: Vec<ActionSharing>,
}

#[derive(Deserialize)]
struct RawSharing {
    schema: String,
    sharing: String,
    #[serde(default)]
    actions: Vec<RawAction>,
}

#[derive(Deserialize)]
struct RawAction {
    id: String,
    shareable: bool,
    #[serde(default)]
    reason: String,
}

/// Read the document `repro cache sharing --json` prints.
pub fn parse_sharing(stdout: &str) -> Result<SharingReport, String> {
    let raw: RawSharing = serde_json::from_str(stdout)
        .map_err(|e| format!("the sharing report is not JSON of its schema: {e}"))?;
    if raw.schema != SHARING_SCHEMA {
        return Err(format!(
            "the sharing report has schema {}, expected {SHARING_SCHEMA}",
            raw.schema
        ));
    }
    let sharing = match raw.sharing.as_str() {
        "per-library" => Sharing::PerLibrary,
        "per-build" => Sharing::PerBuild,
        "none" => Sharing::None,
        other => {
            return Err(format!(
                "the sharing report says {other:?}, which is not a verdict of {SHARING_SCHEMA}"
            ));
        }
    };
    Ok(SharingReport {
        sharing,
        actions: raw
            .actions
            .into_iter()
            .map(|a| ActionSharing {
                id: a.id,
                shareable: a.shareable,
                reason: a.reason,
            })
            .collect(),
    })
}

/// One action a build ran, and what it declared as outputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltAction {
    /// The action's id.
    pub id: String,
    /// Its declared outputs, absolute.
    pub outputs: Vec<PathBuf>,
}

/// Read the actions of the build report `repro build --write-report` wrote.
/// A report that lists an action that did not succeed is refused: an
/// artifact is only ever made of the outputs of a build that finished.
pub fn parse_build_report(text: &str) -> Result<Vec<BuiltAction>, String> {
    let report: Value =
        serde_json::from_str(text).map_err(|e| format!("the build report is not JSON: {e}"))?;
    let actions = report
        .get("actions")
        .and_then(Value::as_array)
        .ok_or("the build report has no `actions`")?;
    let mut built = Vec::new();
    for action in actions {
        let id = action
            .get("id")
            .and_then(Value::as_str)
            .ok_or("an action of the build report has no id")?;
        // `repro build` exiting 0 already says the build finished; a report
        // that names a failed action anyway is a disagreement between the
        // two, and an artifact is never made of it.
        let status = action.get("status").and_then(Value::as_str).unwrap_or_default();
        if status.contains("Fail") {
            return Err(format!("action {id} of the build report is {status}"));
        }
        let outputs = action
            .get("evidence")
            .and_then(|e| e.get("declaredOutputs"))
            .and_then(Value::as_array)
            .map(|outputs| {
                outputs.iter().filter_map(Value::as_str).map(PathBuf::from).collect::<Vec<_>>()
            })
            .unwrap_or_default();
        built.push(BuiltAction {
            id: id.to_string(),
            outputs,
        });
    }
    Ok(built)
}

/// A configured `repro`: the program, the store root its tools are realized
/// into, and how it provisions them.
#[derive(Clone, Debug)]
pub struct ReproCli {
    program: String,
    store_root: PathBuf,
    tool_provisioning: Option<String>,
}

impl ReproCli {
    /// `program` is an absolute path, or a bare name looked up on `PATH`,
    /// never a path relative to the working directory (a checkout could
    /// supply one). `store_root` is the directory `repro` realizes tools
    /// into (`REPRO_STORE_ROOT`); it is content addressed and may be shared
    /// by every backend store of a host.
    pub fn new(program: &str, store_root: &Path) -> Result<Self, String> {
        let is_path = program.contains('/') || program.contains('\\');
        if program.is_empty()
            || program.starts_with('-')
            || (is_path && !Path::new(program).is_absolute())
        {
            return Err(format!(
                "repro {program:?} must be an absolute path or a bare program name"
            ));
        }
        if !store_root.is_absolute() {
            return Err("the repro store root must be an absolute path".to_string());
        }
        Ok(Self {
            program: program.to_string(),
            store_root: store_root.to_path_buf(),
            tool_provisioning: None,
        })
    }

    /// The same `repro` with `--tool-provisioning=<mode>` on every graph
    /// command (default: each project's own `defaultToolProvisioning`).
    pub fn with_tool_provisioning(mut self, mode: Option<String>) -> Self {
        self.tool_provisioning = mode;
        self
    }

    /// The program.
    pub fn program(&self) -> &str {
        &self.program
    }

    /// The store root.
    pub fn store_root(&self) -> &Path {
        &self.store_root
    }

    fn command(&self, cwd: &Path, args: &[String]) -> Command {
        let mut command = Command::new(&self.program);
        command.current_dir(cwd).args(args);
        for variable in REDIRECTING_VARIABLES {
            command.env_remove(variable);
        }
        // Same-host reuse only: no remote binary cache is read or written
        // whatever the invoking shell configures, and the portable identity
        // is the engine's default.
        for (name, _) in std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v))) {
            if name.starts_with("REPRO_BINARY_CACHE_") {
                command.env_remove(name);
            }
        }
        command
            .env_remove("REPRO_PORTABLE_CACHE")
            .env("REPRO_STORE_ROOT", &self.store_root)
            .env("REPRO_CACHE_DISABLE", "1")
            .env("REPROBUILD_NO_RUNQUOTA", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null());
        command
    }

    fn run(&self, cwd: &Path, args: &[String]) -> Result<std::process::Output, String> {
        std::fs::create_dir_all(&self.store_root).map_err(|e| {
            format!(
                "cannot create the repro store root {}: {e}",
                self.store_root.display()
            )
        })?;
        self.command(cwd, args).reliable_output().map_err(|e| {
            format!(
                "cannot run {}: {e} (is Reprobuild {}.{}.{} or newer installed?)",
                self.program, MINIMUM_REPRO.0, MINIMUM_REPRO.1, MINIMUM_REPRO.2
            )
        })
    }

    fn run_ok(&self, cwd: &Path, args: &[String]) -> Result<String, String> {
        let output = self.run(cwd, args)?;
        if !output.status.success() {
            return Err(failure(&self.program, args, &output));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn graph_flags(&self, action_cache: &Path) -> Vec<String> {
        let mut flags = vec![
            "--json".to_string(),
            format!("--action-cache-root={}", action_cache.display()),
        ];
        if let Some(mode) = &self.tool_provisioning {
            flags.push(format!("--tool-provisioning={mode}"));
        }
        flags
    }

    /// The version `repro --version` prints (`0.2.29`).
    pub fn version(&self) -> Result<String, String> {
        let out = self.run_ok(Path::new("/"), &["--version".to_string()])?;
        out.split_whitespace()
            .last()
            .map(str::to_string)
            .ok_or_else(|| format!("{} --version printed {out:?}", self.program))
    }

    /// Refuse a `repro` older than the commands the backend runs.
    pub fn require_capabilities(&self) -> Result<(), String> {
        let version = self.version()?;
        let mut parts = version.split(['.', '-']).map(|p| p.parse::<u64>().unwrap_or(0));
        let found = (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        );
        if found < MINIMUM_REPRO {
            return Err(format!(
                "{} is repro {version}; the Reprobuild cache backend needs {}.{}.{} or newer \
                 (`repro cache key`, `explain` and `sharing`)",
                self.program, MINIMUM_REPRO.0, MINIMUM_REPRO.1, MINIMUM_REPRO.2
            ));
        }
        Ok(())
    }

    /// `repro cache sharing`: whether the project at `project` can be served
    /// to another checkout, and per action why not.
    pub fn sharing(&self, project: &Path, action_cache: &Path) -> Result<SharingReport, String> {
        let mut args = vec!["cache".to_string(), "sharing".to_string(), ".".to_string()];
        args.extend(self.graph_flags(action_cache));
        parse_sharing(&self.run_ok(project, &args)?)
    }

    /// `repro cache key`: the `reprobuild.action-key.v1` document of one
    /// action of the project at `project`.
    pub fn key(
        &self,
        project: &Path,
        action_id: &str,
        action_cache: &Path,
    ) -> Result<Value, String> {
        let mut args = vec![
            "cache".to_string(),
            "key".to_string(),
            format!(".#{action_id}"),
        ];
        args.extend(self.graph_flags(action_cache));
        let stdout = self.run_ok(project, &args)?;
        let document: Value = serde_json::from_str(&stdout)
            .map_err(|e| format!("the key document of {action_id} is not JSON: {e}"))?;
        if document.get("schema").and_then(Value::as_str) != Some(KEY_SCHEMA) {
            return Err(format!(
                "the key document of {action_id} is not {KEY_SCHEMA}"
            ));
        }
        Ok(document)
    }

    /// `repro cache explain`: the `reprobuild.key-explanation.v1` document
    /// comparing the two key documents `a` and `b` (files).
    pub fn explain(&self, a: &Path, b: &Path, action_cache: &Path) -> Result<Value, String> {
        let mut args = vec![
            "cache".to_string(),
            "explain".to_string(),
            a.display().to_string(),
            b.display().to_string(),
        ];
        args.extend(self.graph_flags(action_cache));
        let stdout = self.run_ok(Path::new("/"), &args)?;
        let document: Value = serde_json::from_str(&stdout)
            .map_err(|e| format!("the key explanation is not JSON: {e}"))?;
        if document.get("schema").and_then(Value::as_str) != Some(EXPLANATION_SCHEMA) {
            return Err(format!("the key explanation is not {EXPLANATION_SCHEMA}"));
        }
        Ok(document)
    }

    /// `repro build` of the project at `project`, with the report written to
    /// `report`: the actions it ran and their declared outputs.
    pub fn build(
        &self,
        project: &Path,
        action_cache: &Path,
        report: &Path,
    ) -> Result<Vec<BuiltAction>, String> {
        let mut args = vec![
            "build".to_string(),
            "--daemon=off".to_string(),
            "--no-runquota".to_string(),
            format!("--action-cache-root={}", action_cache.display()),
            "--measure=trace,cache-evidence".to_string(),
            format!("--write-report={}", report.display()),
        ];
        if let Some(mode) = &self.tool_provisioning {
            args.push(format!("--tool-provisioning={mode}"));
        }
        self.run_ok(project, &args)?;
        let text = std::fs::read_to_string(report)
            .map_err(|e| format!("the build wrote no report at {}: {e}", report.display()))?;
        parse_build_report(&text)
    }
}

fn failure(program: &str, args: &[String], output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    // What names a failure is its last lines, and a build prints a stream of
    // compiler warnings and progress redraws before them: those are left out
    // (progress redraws with `\r`, one "line" per frame).
    let tail = |text: &str| {
        let lines: Vec<&str> = text
            .split(['\n', '\r'])
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("warning:"))
            .filter(|line| !line.starts_with('[') || !line.contains("checked="))
            .collect();
        lines[lines.len().saturating_sub(20)..].join("\n")
    };
    format!(
        "{program} {} failed ({}): {}{}",
        args.join(" "),
        output.status,
        tail(&stderr),
        if stderr.trim().is_empty() {
            tail(&stdout)
        } else {
            String::new()
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sharing_report_is_read_by_its_schema() {
        let report = parse_sharing(
            r#"{"schema":"reprobuild.cache-sharing.v1","sharing":"per-library",
                "actions":[{"id":"a","shareable":true},{"id":"b","shareable":false,"reason":"timestamp"}]}"#,
        )
        .expect("a v1 report");
        assert_eq!(report.sharing, Sharing::PerLibrary);
        assert_eq!(report.actions.len(), 2);
        assert_eq!(report.actions[1].reason, "timestamp");
    }

    #[test]
    fn another_schema_or_verdict_is_refused() {
        assert!(
            parse_sharing(r#"{"schema":"reprobuild.cache-sharing.v2","sharing":"none"}"#)
                .unwrap_err()
                .contains("v2")
        );
        assert!(
            parse_sharing(r#"{"schema":"reprobuild.cache-sharing.v1","sharing":"some"}"#)
                .unwrap_err()
                .contains("\"some\"")
        );
    }

    #[test]
    fn a_build_report_yields_each_actions_outputs() {
        let built = parse_build_report(
            r#"{"actions":[{"id":"x","status":"asSucceeded",
                "evidence":{"declaredOutputs":["/w/out/x.o"]}},
                {"id":"y","status":"asSucceeded"}]}"#,
        )
        .expect("a report");
        assert_eq!(built[0].outputs, vec![PathBuf::from("/w/out/x.o")]);
        assert!(built[1].outputs.is_empty());
    }

    #[test]
    fn a_failed_action_in_a_report_is_refused() {
        let error =
            parse_build_report(r#"{"actions":[{"id":"x","status":"asFailed"}]}"#).unwrap_err();
        assert!(error.contains("asFailed"), "{error}");
    }

    #[test]
    fn a_relative_program_is_refused() {
        let store = Path::new("/tmp/store");
        assert!(ReproCli::new("./repro", store).is_err());
        assert!(ReproCli::new("-x", store).is_err());
        assert!(ReproCli::new("repro", store).is_ok());
        assert!(ReproCli::new("repro", Path::new("relative")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_names_the_error_not_the_warnings_before_it() {
        use std::os::unix::process::ExitStatusExt;
        let stderr = "warning: Unrecognized C flag from NIX_CFLAGS_COMPILE: -fx\n\
                      [++++++++++++......] checked=1/2 running=1\r\
                      [############......] checked=2/2 built=1/2\r\
                      repro: error: action alpha-compile exited 1\n";
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        };
        let message = failure("repro", &["build".to_string()], &output);
        assert!(
            message.contains("repro: error: action alpha-compile exited 1"),
            "{message}"
        );
        assert!(!message.contains("NIX_CFLAGS_COMPILE"), "{message}");
        assert!(!message.contains("checked="), "{message}");
    }
}
