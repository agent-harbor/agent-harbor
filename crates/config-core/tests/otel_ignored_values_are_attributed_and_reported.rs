// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the `[telemetry.otel]` trusted-layer rule (`config_core::otel_floor`)
//! says about a value it kept out of the merged document:
//!
//! - the value that stands instead is the **trusted** layer's own, and both
//!   the provenance and the reported [`FlooredValue::trusted_scope`] name that
//!   trusted layer, even when another untrusted layer repeated the same value
//!   (`otel_floor::apply` keeps "`provenance`'s winners consistent with what
//!   `json` now holds"; `trusted_scope` is "the trusted layer whose value
//!   stands instead");
//! - each kept-out value is reported on standard error once per process for
//!   each key, layer and file, naming the key and the layer and never the
//!   value (`otel_floor::warn_about_floored_values`).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Trusted-layer export
//! settings" ("The highest trusted layer's value stands") and
//! `specs/Configuration.md` § "Security-critical keys and the monotonic policy
//! floor" (the `telemetry.otel.*` rows). No mocks: real files at the user,
//! repository and repo-user scopes through the production loader.

mod support;

use std::io::Write as _;
use std::path::{Path, PathBuf};

use config_core::otel_floor::{FlooredReason, FlooredValue};
use config_core::{FileLayerPolicy, Resolved, Scope, load_all_with_workspace_file};
use serde_json::{Value, json};
use support::logged;

/// Where the repository's in-tree files sit below the test directory.
const REPO_FILE: &str = "repo/.agents/config.toml";
const REPO_USER_FILE: &str = "repo/.agents/config.user.toml";

/// Resolve a user file, a repository file and (optionally) a repo-user file
/// written into `dir`; there is no system file. Every layer must be valid.
fn resolve(
    dir: &Path,
    user: &str,
    repo: &str,
    repo_user: Option<&str>,
) -> Result<Resolved, String> {
    let write = |name: &str, text: &str| -> Result<PathBuf, String> {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().ok_or("a layer path has a parent")?)
            .map_err(|error| error.to_string())?;
        std::fs::write(&path, text).map_err(|error| error.to_string())?;
        Ok(path)
    };
    let paths = config_core::paths::Paths {
        system: dir.join("absent-system.toml"),
        user: write("user.toml", user)?,
        repo: Some(write(REPO_FILE, repo)?),
        repo_user: repo_user.map(|text| write(REPO_USER_FILE, text)).transpose()?,
        cli_config: None,
    };
    load_all_with_workspace_file(&paths, None, &[], None, FileLayerPolicy::RejectInvalid)
        .map_err(|error| format!("did not resolve: {error:#}"))
}

fn otel(resolved: &Resolved) -> Value {
    resolved.json.pointer("/telemetry/otel").cloned().unwrap_or(Value::Null)
}

/// When an untrusted layer's export setting is ignored, the value that stands is attributed to the trusted layer that set it, never to a repository file that merely repeated it.
///
/// The user's file configures a collector and keeps prompts out; the
/// repository's `.agents/config.toml` repeats both values (a repetition of a
/// trusted value ignores nothing), and its `.agents/config.user.toml` points
/// export at its own collector and turns prompts on. The repo-user values are
/// kept out, and the endpoint and the prompt switch that stand are the user's:
/// the provenance names the user's layer as their winner and each reported
/// value names it as the trusted layer, not the untrusted repository file
/// whose repetition happens to be equal.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#security-critical-keys-and-the-monotonic-policy-floor
#[test]
fn an_ignored_value_is_replaced_by_the_trusted_layer_that_set_it() {
    logged(
        "an_ignored_value_is_replaced_by_the_trusted_layer_that_set_it",
        |log| {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let trusted = "[telemetry.otel]\n\
                           endpoint = \"https://collector.user.example\"\n\
                           include_prompts = false\n";
            let resolved = resolve(
                dir.path(),
                trusted,
                // The repository repeats the user's values.
                trusted,
                Some(
                    "[telemetry.otel]\n\
                     endpoint = \"https://collector.repo-user.example\"\n\
                     include_prompts = true\n",
                ),
            )?;
            let table = otel(&resolved);
            log.line(format!(
                "otel: {table}\nwinners: {:?}\nfloored: {:?}",
                resolved.provenance.winner, resolved.otel_floor
            ));

            ensure_eq!(
                log,
                table.get("endpoint"),
                Some(&json!("https://collector.user.example")),
                "the user's endpoint stands"
            );
            ensure_eq!(
                log,
                table.get("include_prompts"),
                Some(&json!(false)),
                "the user's prompt switch stands"
            );
            for key in ["telemetry.otel.endpoint", "telemetry.otel.include_prompts"] {
                ensure_eq!(
                    log,
                    resolved.provenance.winner.get(key),
                    Some(&Scope::User),
                    "the provenance names the trusted layer as {key}'s winner"
                );
            }

            let repo_user = Some(dir.path().join(REPO_USER_FILE));
            let expected = vec![
                FlooredValue {
                    key: "telemetry.otel.endpoint".to_string(),
                    scope: Scope::RepoUser,
                    origin: repo_user.clone(),
                    trusted_scope: Some(Scope::User),
                    reason: FlooredReason::TrustedScopesOnly,
                },
                FlooredValue {
                    key: "telemetry.otel.include_prompts".to_string(),
                    scope: Scope::RepoUser,
                    origin: repo_user,
                    trusted_scope: Some(Scope::User),
                    reason: FlooredReason::WideningClamped,
                },
            ];
            ensure_eq!(
                log,
                resolved.otel_floor.clone(),
                expected,
                "each kept-out value names the repo-user layer and the trusted user layer"
            );
            Ok(())
        },
    );
}

/// The environment variable that turns a run of the reporting test into the
/// child process it starts: it names the directory holding the layers the
/// child resolves.
const CHILD_DIR: &str = "CONFIG_CORE_OTEL_WARNING_TEST_CHILD_DIR";

/// The user's trusted collector.
const REPORTING_USER: &str = "[telemetry.otel]\nendpoint = \"https://collector.user.example\"\n";

/// A repository that tries its own collector and a credential reference.
const REPORTING_REPO: &str = "[telemetry.otel]\n\
                              endpoint = \"https://collector.repo.example\"\n\
                              api_key_env = \"GITHUB_TOKEN\"\n";

/// Every value the trusted-layer rule keeps out is reported on standard error once per process for each key, layer and file, naming the key and the layer and never the value.
///
/// The warning goes to the process's standard error (configuration is
/// resolved before logging exists), so the test runs the resolution in a
/// child process — this test binary, re-run for this test alone — and reads
/// the child's standard error. The child resolves the same files twice: the
/// second resolution keeps the same values out and reports nothing new.
///
/// @tag config-core
/// @tag unit
/// @spec specs/OpenTelemetry-Observability-Export.md#trusted-layer-export-settings
#[test]
fn ignored_values_are_reported_once_on_standard_error() {
    logged(
        "ignored_values_are_reported_once_on_standard_error",
        |log| {
            if let Some(dir) = std::env::var_os(CHILD_DIR) {
                // The child: resolve twice in one process, and report what
                // was kept out so the parent can tell a silent resolution
                // from one that kept nothing out.
                let dir = PathBuf::from(dir);
                for round in 0..2 {
                    let resolved = resolve(&dir, REPORTING_USER, REPORTING_REPO, None)?;
                    let keys: Vec<&str> =
                        resolved.otel_floor.iter().map(|floored| floored.key.as_str()).collect();
                    // Written to stdout directly: the workspace's clippy
                    // configuration forbids `println!`.
                    writeln!(
                        std::io::stdout().lock(),
                        "child round {round} kept out: {keys:?}"
                    )
                    .map_err(|error| error.to_string())?;
                }
                return Ok(());
            }

            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let test_binary = std::env::current_exe().map_err(|error| error.to_string())?;
            // The child's output goes to files, in a directory of their own so
            // the layers' directory holds only layers: the workspace's clippy
            // configuration forbids `Command::output` (#681).
            let outputs = tempfile::tempdir().map_err(|error| error.to_string())?;
            let stdout_path = outputs.path().join("child.stdout");
            let stderr_path = outputs.path().join("child.stderr");
            let stdout_file =
                std::fs::File::create(&stdout_path).map_err(|error| error.to_string())?;
            let stderr_file =
                std::fs::File::create(&stderr_path).map_err(|error| error.to_string())?;
            let status = std::process::Command::new(test_binary)
                .args([
                    "--exact",
                    "ignored_values_are_reported_once_on_standard_error",
                    "--nocapture",
                    "--test-threads",
                    "1",
                ])
                .env(CHILD_DIR, dir.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::from(stdout_file))
                .stderr(std::process::Stdio::from(stderr_file))
                .status()
                .map_err(|error| format!("could not run the child: {error}"))?;
            let stdout =
                std::fs::read_to_string(&stdout_path).map_err(|error| error.to_string())?;
            let stderr =
                std::fs::read_to_string(&stderr_path).map_err(|error| error.to_string())?;
            log.line(format!(
                "child status: {status:?}\nchild stdout:\n{stdout}\nchild stderr:\n{stderr}"
            ));
            ensure!(log, status.success(), "the child's resolutions succeed");
            // Vacuity guard: the child did run the resolutions, and both kept
            // the repository's values out.
            let kept_out =
                "kept out: [\"telemetry.otel.api_key_env\", \"telemetry.otel.endpoint\"]";
            for round in 0..2 {
                ensure!(
                    log,
                    stdout.contains(&format!("child round {round} {kept_out}")),
                    "round {round} kept the repository's values out"
                );
            }

            let warnings: Vec<&str> = stderr
                .lines()
                .filter(|line| line.starts_with("warning: [telemetry.otel] "))
                .collect();
            let repo_layer = format!(
                "set by the repo layer ({})",
                dir.path().join(REPO_FILE).display()
            );
            for key in ["telemetry.otel.api_key_env", "telemetry.otel.endpoint"] {
                let reported = warnings
                    .iter()
                    .filter(|line| line.contains(&format!("`{key}` {repo_layer} is ignored")))
                    .count();
                ensure_eq!(
                    log,
                    reported,
                    1,
                    "{key} is reported once, naming the repository layer and its file"
                );
            }
            ensure_eq!(
                log,
                warnings.len(),
                2,
                "nothing else is reported, and the second resolution reports nothing again"
            );
            for value in ["https://collector.repo.example", "GITHUB_TOKEN"] {
                ensure!(
                    log,
                    !stderr.contains(value),
                    "the warnings never quote the value {value:?}"
                );
            }
            Ok(())
        },
    );
}
