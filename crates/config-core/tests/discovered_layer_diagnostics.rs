// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A discovered layer, or a value in one, that cannot be used is **reported
//! and skipped**, never fatal under the lenient policy, and never reported with
//! a value from the layer (`specs/Configuration.md` §"A layer that does not
//! load" and §"Enforcement at load"):
//!
//! - the workspace file of the selected source (`.agents/workspace.toml`) is a
//!   discovered layer like the system, user and repository files: one that does
//!   not validate is recorded in `Resolved::layer_errors` and skipped under
//!   `FileLayerPolicy::IgnoreInvalid`, and refused under `RejectInvalid`;
//! - a daemon-wide key set in a layer its scope does not admit is removed from
//!   that layer, and each `(layer, key)` pair is warned about on standard error
//!   once per process, naming the key, the layer and its file
//!   (`config_core::warn_about_scope_refusals`).
//!
//! The warning goes to the process's standard error rather than to the log
//! (configuration is resolved before logging is initialized), and its dedupe is
//! per process, so the test that checks it resolves in a child process (this
//! test binary again, selecting that one test) and reads what the child wrote.

mod support;

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use config_core::paths::Paths;
use config_core::workspace_file::{
    LoadedRevision, SourceLocator, WORKSPACE_FILE_PATH, WorkspaceFileLayer,
};
use config_core::{
    FileLayerPolicy, LayerFault, LayerLoadErrorKind, Scope, load_all, load_all_with_workspace_file,
};
use serde_json::json;
use support::logged;

/// Write `contents` to `relative` under `root`, creating its directory.
fn write(root: &Path, relative: &str, contents: &str) -> Result<PathBuf, String> {
    let path = root.join(relative);
    let parent = path.parent().ok_or("a layer file has a parent directory")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    std::fs::write(&path, contents).map_err(|error| error.to_string())?;
    Ok(path)
}

/// An unenrolled root-checkout workspace file of `contents`, named by its
/// working-tree path under `dir`.
fn workspace_file(dir: &Path, contents: &str) -> WorkspaceFileLayer {
    WorkspaceFileLayer {
        locator: SourceLocator {
            repository: ".".to_string(),
            path: WORKSPACE_FILE_PATH.to_string(),
        },
        origin: dir.join(WORKSPACE_FILE_PATH).display().to_string(),
        contents: contents.to_string(),
        loaded_revision: LoadedRevision::Uncommitted,
        enrolled: None,
    }
}

/// A workspace file that does not validate is recorded with its failing key
/// and skipped whole under the lenient policy while the other layers resolve,
/// and is refused under the strict policy, never quoting its values.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#a-layer-that-does-not-load
#[test]
fn an_invalid_workspace_file_is_recorded_and_skipped_not_fatal() {
    logged(
        "an_invalid_workspace_file_is_recorded_and_skipped_not_fatal",
        |log| {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let paths = Paths {
                system: dir.path().join("absent-system.toml"),
                user: write(dir.path(), "user.toml", "ui = \"tui\"\n")?,
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let lenient = |layer: &WorkspaceFileLayer| {
                load_all_with_workspace_file(
                    &paths,
                    None,
                    &[],
                    Some(layer),
                    FileLayerPolicy::IgnoreInvalid,
                )
            };

            // PREMISE: a valid workspace file is read at its scope.
            let valid = workspace_file(dir.path(), "editor = \"workspace-editor\"\n");
            let resolved = lenient(&valid).map_err(|error| format!("{error:#}"))?;
            ensure!(
                log,
                resolved.layer_errors.is_empty(),
                "a valid workspace file records no error: {:?}",
                resolved.layer_errors
            );
            ensure_eq!(
                log,
                resolved.provenance.winner.get("editor"),
                Some(&Scope::WorkspaceFile),
                "the premise: the valid workspace file sets editor"
            );

            // One valid key beside one schema fault (`log-level` is a string).
            let invalid = workspace_file(
                dir.path(),
                "editor = \"workspace-editor\"\nlog-level = 424242\n",
            );
            let resolved = lenient(&invalid).map_err(|error| {
                format!("the lenient policy refused a discovered workspace file: {error:#}")
            })?;
            ensure_eq!(
                log,
                resolved.layer_errors.len(),
                1,
                "one layer did not load: {:?}",
                resolved.layer_errors
            );
            let error = &resolved.layer_errors[0];
            ensure_eq!(log, error.scope, Scope::WorkspaceFile, "the error's scope");
            ensure_eq!(
                log,
                error.kind,
                LayerLoadErrorKind::Invalid,
                "the error's kind"
            );
            ensure_eq!(
                log,
                error.path.clone(),
                PathBuf::from(&invalid.origin),
                "the error names the workspace file"
            );
            ensure!(
                log,
                error.faults.iter().any(|fault| matches!(
                    fault,
                    LayerFault::Key { key, .. } if key == "log-level"
                )),
                "the fault names the failing key: {:?}",
                error.faults
            );
            ensure!(
                log,
                !error.to_string().contains("424242"),
                "the report quotes a value: {error}"
            );
            // Skipped whole, and the other layers still resolve.
            ensure_eq!(
                log,
                resolved.json.get("editor"),
                None,
                "the valid half of the workspace file is not merged"
            );
            ensure_eq!(
                log,
                resolved.json.get("ui"),
                Some(&json!("tui")),
                "the user file still resolves"
            );
            ensure!(
                log,
                resolved.layers.iter().all(|layer| layer.scope != Scope::WorkspaceFile),
                "no workspace-file layer was merged: {:?}",
                resolved.layers
            );

            // The strict policy refuses the same file, naming it and the key.
            let refusal = match load_all_with_workspace_file(
                &paths,
                None,
                &[],
                Some(&invalid),
                FileLayerPolicy::RejectInvalid,
            ) {
                Ok(_) => return Err("the strict policy accepted an invalid workspace file".into()),
                Err(error) => format!("{error:#}"),
            };
            log.line(format!("strict refusal: {refusal}"));
            ensure!(
                log,
                refusal.contains(&invalid.origin) && refusal.contains("log-level"),
                "the refusal names the file and the key: {refusal}"
            );
            ensure!(
                log,
                !refusal.contains("424242"),
                "the refusal quotes a value: {refusal}"
            );
            Ok(())
        },
    );
}

/// Names, in the child process the warning test starts, the directory holding
/// the layers the child resolves. Deliberately not an `AH_*` variable: those
/// are read as the environment configuration layer.
const CHILD_DIR_ENV: &str = "CONFIG_CORE_TEST_SCOPE_WARNING_CHILD_DIR";

/// What the child writes to standard error after each of its two resolutions,
/// so the parent can tell which resolution printed which warning.
const AFTER_RESOLUTION: [&str; 2] = [
    "--- config-core test child: first resolution done ---",
    "--- config-core test child: second resolution done ---",
];

/// The daemon-wide keys the repository file sets, which a repository layer
/// may not set.
const REFUSED_KEYS: [&str; 2] = ["repository-fetcher.interval", "repository-fetcher.exclude"];

/// Text in every value the repository file sets for [`REFUSED_KEYS`].
const VALUE_TEXT: &str = "never-printed";

/// A repository file that sets an ordinary key and the two [`REFUSED_KEYS`].
const REPO_FILE: &str = "editor = \"repo-editor\"\n\n[repository-fetcher]\n\
                         interval = \"never-printed-interval\"\n\
                         exclude = [\"github.com/never-printed/*\"]\n";

/// The layers of the warning test: only the repository file under `dir`.
fn repository_only(dir: &Path) -> Paths {
    Paths {
        system: dir.join("absent-system.toml"),
        user: dir.join("absent-user.toml"),
        repo: Some(dir.join("repo/.agents/config.toml")),
        repo_user: None,
        cli_config: None,
    }
}

/// The child's half of the warning test: resolve the same layers twice in
/// this one process, marking standard error after each resolution.
fn resolve_twice_in_this_process(name: &str, dir: &Path) {
    logged(&format!("{name}-child"), |log| {
        let paths = repository_only(dir);
        for marker in AFTER_RESOLUTION {
            let resolved = load_all(&paths, None).map_err(|error| format!("{error:#}"))?;
            let mut refused: Vec<&str> = resolved
                .provenance
                .scope_refusals
                .iter()
                .filter(|refusal| refusal.scope == Scope::Repo)
                .map(|refusal| refusal.key.as_str())
                .collect();
            refused.sort_unstable();
            let mut expected = REFUSED_KEYS.to_vec();
            expected.sort_unstable();
            log.line(format!("refused from the repository layer: {refused:?}"));
            ensure_eq!(
                log,
                refused,
                expected,
                "the repository layer's daemon-wide keys are refused"
            );
            ensure_eq!(
                log,
                resolved.json.get("editor"),
                Some(&json!("repo-editor")),
                "the repository layer's other keys load"
            );
            writeln!(std::io::stderr().lock(), "{marker}").map_err(|error| error.to_string())?;
        }
        Ok(())
    });
}

/// Each daemon-wide key refused from a layer is warned about on standard error
/// once per process, naming the key, the layer and its file and never the
/// value, while a second resolution in the same process does not repeat it.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#enforcement-at-load
#[test]
fn a_refused_daemon_wide_key_is_warned_about_once_per_process() {
    const NAME: &str = "a_refused_daemon_wide_key_is_warned_about_once_per_process";
    if let Some(dir) = std::env::var_os(CHILD_DIR_ENV) {
        resolve_twice_in_this_process(NAME, Path::new(&dir));
        return;
    }
    logged(NAME, |log| {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let repo = write(dir.path(), "repo/.agents/config.toml", REPO_FILE)?;
        let stdout_path = dir.path().join("child.stdout");
        let stderr_path = dir.path().join("child.stderr");
        let stdout = File::create(&stdout_path).map_err(|error| error.to_string())?;
        let stderr = File::create(&stderr_path).map_err(|error| error.to_string())?;
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let status = Command::new(exe)
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD_DIR_ENV, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .status()
            .map_err(|error| format!("start the child: {error}"))?;
        let stdout = std::fs::read_to_string(&stdout_path).map_err(|error| error.to_string())?;
        let stderr = std::fs::read_to_string(&stderr_path).map_err(|error| error.to_string())?;
        log.line(format!(
            "child {status}\n--- stdout\n{stdout}--- stderr\n{stderr}--- end"
        ));
        ensure!(log, status.success(), "the child failed: {status}");
        // Vacuity guard: the child ran exactly this test.
        ensure!(
            log,
            stdout.contains("1 passed"),
            "the child did not run the test"
        );

        let (first, rest) = stderr
            .split_once(AFTER_RESOLUTION[0])
            .ok_or("the child did not finish its first resolution")?;
        let (second, _) = rest
            .split_once(AFTER_RESOLUTION[1])
            .ok_or("the child did not finish its second resolution")?;
        // The repository layer as the warning names it, with its tier.
        let layer = Scope::Repo.layer_label(Scope::Repo.trust_tier());
        let names_file = format!(" at {}:", repo.display());
        for key in REFUSED_KEYS {
            let warnings = |text: &str| -> Vec<String> {
                let prefix = format!("warning: ignoring {key} from the {layer} layer");
                text.lines()
                    .filter(|line| line.starts_with(&prefix))
                    .map(str::to_string)
                    .collect()
            };
            let printed = warnings(first);
            ensure_eq!(
                log,
                printed.len(),
                1,
                "{key}: the first resolution warns once, naming the {layer} layer: {printed:?}"
            );
            ensure!(
                log,
                printed[0].contains(&names_file),
                "{key}: the warning names the layer's file ({names_file}): {}",
                printed[0]
            );
            ensure_eq!(
                log,
                warnings(second),
                Vec::<String>::new(),
                "{key}: the second resolution in the same process does not warn again"
            );
        }
        ensure!(
            log,
            !stderr.contains(VALUE_TEXT),
            "a refused value reached standard error"
        );
        Ok(())
    });
}
