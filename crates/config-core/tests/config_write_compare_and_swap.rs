// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The compare-and-swap commit every configuration writer publishes through
//! (`specs/Configuration.md` §"Compare-and-swap: never overwrite a concurrent
//! change"; the `config_core::writer` doc comments).
//!
//! A change another writer saves between this writer's base read and its
//! publish is caught by the content fingerprint, kept, and this writer's patch
//! is re-applied on top of it, on the atomic swap and on the check-then-rename
//! fallback alike: also when the change leaves the file the same size, and
//! when the other writer creates a file that did not exist yet.
//! `CasOptions::max_conflicts` conflicts are absorbed; one more fails with a
//! conflict error naming the file, and the other writer's version stays in
//! place. A destination that exists but cannot be read fails as such: it is
//! neither patched as if it were a missing, empty file nor reported as a
//! concurrent writer.
//!
//! The other writer acts inside the race window, through the documented seam
//! (`writer::test_hooks`) or from inside the patch, which runs after the base
//! read and before the publish. It saves the way an editor does, a sibling
//! file renamed over the destination, so each of its saves is a new file and
//! the outcome does not depend on the clock's resolution.

// Unix only, like the in-file `test_config_cas_detects_concurrent_writer`:
// the atomic-swap leg expects `renameat2`/`renamex_np`, and the Windows
// `ReplaceFileW` swap and its rename-over-an-open-file rules are not what
// these tests establish.
#![cfg(unix)]

mod support;

use std::cell::Cell;
use std::path::{Path, PathBuf};

use config_core::writer::{self, CasOptions, CommitMethod};
use support::logged;

/// The configuration file every test writes, in its own fresh directory.
fn config_in(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("config.toml")
}

/// Save `text` at `path` as an editor does: write a sibling file, then rename
/// it over `path`.
fn editor_save(path: &Path, text: &str) {
    let staged = path.with_extension("editor-save");
    std::fs::write(&staged, text).expect("stage the other writer's save");
    std::fs::rename(&staged, path).expect("publish the other writer's save");
}

/// `base` with `key` set to `value` on the format-preserving document model:
/// the patch `writer::write_config_key_cas` commits.
fn set_key(base: &str, key: &str, value: toml::Value) -> anyhow::Result<String> {
    let mut document = writer::parse_config_document(base, Path::new("config.toml"))?;
    writer::set_dotted_item(&mut document, key, &value)?;
    Ok(document.to_string())
}

/// The text of the file at `path`.
fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|err| format!("read {}: {err}", path.display()))
}

/// The file at `path`, parsed as TOML.
fn parsed(path: &Path) -> Result<toml::Value, String> {
    let text = read(path)?;
    text.parse::<toml::Value>()
        .map_err(|err| format!("{} does not parse: {err}\n{text}", path.display()))
}

/// The string at `key` of `document`, if it is one.
fn string_at<'a>(document: &'a toml::Value, key: &str) -> Option<&'a str> {
    document.get(key).and_then(toml::Value::as_str)
}

/// What `dir` holds besides the configuration file and its lock sidecar: a
/// temporary file, a swapped-out copy or a staged save left behind.
fn leftovers(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("list the directory")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "config.toml" && name != "config.toml.lock")
        .collect();
    names.sort();
    names
}

/// The two commit methods, each with the options that select it: the atomic
/// swap where the filesystem offers one (all the filesystems the tests run on
/// do), and the check-then-rename fallback.
fn both_methods() -> [(CommitMethod, CasOptions); 2] {
    [
        (CommitMethod::AtomicSwap, CasOptions::default()),
        (
            CommitMethod::CheckThenRename,
            CasOptions {
                disable_atomic_swap: true,
                ..CasOptions::default()
            },
        ),
    ]
}

/// A patch that sets `ours = true`, while another writer saves a new
/// `revision` of the file during each of its first `saves` evaluations: after
/// this writer read its base and before it publishes, so each of those
/// evaluations ends in a conflict. `evaluations` counts the calls.
fn racing_patch<'a>(
    path: &'a Path,
    saves: usize,
    evaluations: &'a Cell<usize>,
) -> impl Fn(&str) -> anyhow::Result<String> + 'a {
    move |base: &str| {
        let evaluation = evaluations.get();
        evaluations.set(evaluation + 1);
        if evaluation < saves {
            editor_save(path, &format!("revision = {}\n", evaluation + 1));
        }
        set_key(base, "ours", toml::Value::Boolean(true))
    }
}

/// An edit another writer saves inside the race window is kept and this
/// writer's key re-applied on top of it, even when the edit leaves the file
/// the same size, on both commit methods.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#compare-and-swap-never-overwrite-a-concurrent-change
#[test]
fn a_same_size_concurrent_edit_is_kept_on_both_commit_methods() {
    logged(
        "a_same_size_concurrent_edit_is_kept_on_both_commit_methods",
        |log| {
            for (method, options) in both_methods() {
                let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
                let path = config_in(&dir);
                std::fs::write(&path, "log-level = \"info\"\n").map_err(|err| err.to_string())?;

                // `info` becomes `warn`: the same length, so only the content
                // hash of the fingerprint tells the edit from the base.
                let report = writer::test_hooks::with_external_edit_before_publish(
                    |target| editor_save(target, "log-level = \"warn\"\n"),
                    || {
                        writer::write_config_key_cas(
                            &path,
                            "ui",
                            toml::Value::String("tui".into()),
                            &options,
                        )
                    },
                )
                .map_err(|err| format!("{method:?}: the write failed: {err:#}"))?;

                ensure_eq!(log, report.method, method, "the commit method");
                ensure_eq!(
                    log,
                    report.conflicts,
                    1,
                    "{method:?}: the concurrent edit is caught once"
                );
                let document = parsed(&path)?;
                ensure_eq!(
                    log,
                    string_at(&document, "log-level"),
                    Some("warn"),
                    "{method:?}: the other writer's edit survives"
                );
                ensure_eq!(
                    log,
                    string_at(&document, "ui"),
                    Some("tui"),
                    "{method:?}: this writer's key is re-applied on top of it"
                );
                ensure_eq!(
                    log,
                    leftovers(dir.path()),
                    Vec::<String>::new(),
                    "{method:?}: nothing is left behind"
                );
            }
            Ok(())
        },
    );
}

/// A file another writer creates inside the race window of a write that
/// creates it is kept, and this writer's key is added to it, on both commit
/// methods.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#compare-and-swap-never-overwrite-a-concurrent-change
#[test]
fn a_file_another_writer_creates_first_is_kept() {
    logged("a_file_another_writer_creates_first_is_kept", |log| {
        for (method, options) in both_methods() {
            let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
            let path = config_in(&dir);

            let report = writer::test_hooks::with_external_edit_before_publish(
                |target| editor_save(target, "editor = \"vim\"\n"),
                || {
                    writer::write_config_key_cas(
                        &path,
                        "ui",
                        toml::Value::String("tui".into()),
                        &options,
                    )
                },
            )
            .map_err(|err| format!("{method:?}: the write failed: {err:#}"))?;

            ensure_eq!(
                log,
                report.conflicts,
                1,
                "{method:?}: the file appearing is caught once"
            );
            let document = parsed(&path)?;
            ensure_eq!(
                log,
                string_at(&document, "editor"),
                Some("vim"),
                "{method:?}: the other writer's file survives"
            );
            ensure_eq!(
                log,
                string_at(&document, "ui"),
                Some("tui"),
                "{method:?}: this writer's key is added to it"
            );
            ensure_eq!(
                log,
                leftovers(dir.path()),
                Vec::<String>::new(),
                "{method:?}: nothing is left behind"
            );
        }
        Ok(())
    });
}

/// `max_conflicts` conflicts in a row are absorbed: each time the other
/// writer's version is kept, re-read as the new base and patched again, and
/// the write then lands on its latest version, on both commit methods.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#compare-and-swap-never-overwrite-a-concurrent-change
#[test]
fn max_conflicts_conflicts_in_a_row_are_absorbed() {
    logged("max_conflicts_conflicts_in_a_row_are_absorbed", |log| {
        for (method, options) in both_methods() {
            let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
            let path = config_in(&dir);
            std::fs::write(&path, "revision = 0\n").map_err(|err| err.to_string())?;
            let bound = options.max_conflicts;
            ensure_eq!(log, bound, 5, "the spec's default bound");

            let evaluations = Cell::new(0);
            let patch = racing_patch(&path, bound, &evaluations);
            let report = writer::commit_patch_cas(&path, &patch, &options)
                .map_err(|err| format!("{method:?}: the write failed: {err:#}"))?;

            ensure_eq!(log, report.method, method, "the commit method");
            ensure_eq!(
                log,
                report.conflicts,
                bound,
                "{method:?}: every conflict is counted"
            );
            ensure_eq!(
                log,
                evaluations.get(),
                bound + 1,
                "{method:?}: one patch per conflict, then the one that lands"
            );
            let document = parsed(&path)?;
            ensure_eq!(
                log,
                document.get("revision").and_then(toml::Value::as_integer),
                Some(5),
                "{method:?}: the other writer's latest version is the base"
            );
            ensure_eq!(
                log,
                document.get("ours").and_then(toml::Value::as_bool),
                Some(true),
                "{method:?}: this writer's key is on top of it"
            );
            ensure_eq!(
                log,
                leftovers(dir.path()),
                Vec::<String>::new(),
                "{method:?}: nothing is left behind"
            );
        }
        Ok(())
    });
}

/// One conflict more than `max_conflicts` fails the write with a conflict
/// error naming the file, and leaves the other writer's latest version in
/// place, on both commit methods.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#compare-and-swap-never-overwrite-a-concurrent-change
#[test]
fn a_conflict_beyond_max_conflicts_fails_naming_the_file() {
    logged(
        "a_conflict_beyond_max_conflicts_fails_naming_the_file",
        |log| {
            for (method, options) in both_methods() {
                let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
                let path = config_in(&dir);
                std::fs::write(&path, "revision = 0\n").map_err(|err| err.to_string())?;
                let bound = options.max_conflicts;

                let evaluations = Cell::new(0);
                let patch = racing_patch(&path, bound + 1, &evaluations);
                let error = match writer::commit_patch_cas(&path, &patch, &options) {
                    Ok(report) => {
                        return Err(format!(
                            "{method:?}: the write landed after {} conflicts",
                            report.conflicts
                        ));
                    }
                    Err(err) => format!("{err:#}"),
                };
                log.line(format!("{method:?}: {error}"));

                ensure!(
                    log,
                    error.contains(&path.display().to_string()),
                    "{method:?}: the conflict error names the file: {error}"
                );
                ensure_eq!(
                    log,
                    evaluations.get(),
                    bound + 1,
                    "{method:?}: it gives up at the conflict after the last absorbed one"
                );
                ensure_eq!(
                    log,
                    read(&path)?,
                    format!("revision = {}\n", bound + 1),
                    "{method:?}: the other writer's latest version stays, not this writer's"
                );
                ensure_eq!(
                    log,
                    leftovers(dir.path()),
                    Vec::<String>::new(),
                    "{method:?}: nothing is left behind"
                );
            }
            Ok(())
        },
    );
}

/// A destination that exists but cannot be read (a directory) fails the
/// write without patching anything: it is not taken for a missing, empty
/// file, nor reported as a concurrent writer.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#compare-and-swap-never-overwrite-a-concurrent-change
#[test]
fn a_destination_that_cannot_be_read_is_not_patched() {
    logged("a_destination_that_cannot_be_read_is_not_patched", |log| {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let path = config_in(&dir);
        std::fs::create_dir(&path).map_err(|err| err.to_string())?;

        let evaluations = Cell::new(0);
        let patch = |base: &str| -> anyhow::Result<String> {
            evaluations.set(evaluations.get() + 1);
            set_key(base, "ui", toml::Value::String("tui".into()))
        };
        let error = match writer::commit_patch_cas(&path, &patch, &CasOptions::default()) {
            Ok(report) => return Err(format!("the write landed: {report:?}")),
            Err(err) => format!("{err:#}"),
        };
        log.line(format!("error: {error}"));

        ensure_eq!(
            log,
            evaluations.get(),
            0,
            "without a base there is nothing to patch: {error}"
        );
        ensure!(
            log,
            error.contains(&path.display().to_string()),
            "the error names the file: {error}"
        );
        ensure!(
            log,
            !error.contains("kept changing"),
            "no other writer is involved, so this is no conflict: {error}"
        );
        let untouched = path.is_dir()
            && std::fs::read_dir(&path).map_err(|err| err.to_string())?.next().is_none();
        ensure!(log, untouched, "the directory is left as it was");
        Ok(())
    });
}
