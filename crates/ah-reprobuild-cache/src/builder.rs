// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The builder of the Reprobuild cache backend: a repository of the
//! selection is a Reprobuild project, built by `repro build`, keyed by
//! `repro`'s own cache keys.
//!
//! For every member the builder
//!
//! 1. brings the member's tree into a **working copy** it owns, under the
//!    backend's store (`<work>/<digest of the workspace root>/<repository>/`).
//!    The materialized layout is never written to: a build leaves state
//!    (`.repro/`, tool caches, generated files) that would otherwise appear
//!    in the layout a session works in. The copy's place is a function of
//!    the workspace root, so a relocated layout is built at another path, as
//!    it would be built in place, and a project whose keys name its checkout
//!    is told apart from one that does not (the conformance suite's
//!    `identity-ignores-incidental-paths`). The copy persists between calls,
//!    so a project's provider is compiled once per place rather than once
//!    per request;
//! 2. writes the configuration Agent Harbor passed to the copy's root as
//!    [`CONFIGURATION_FILE`], where a build file that takes a configuration
//!    reads it (and declares the read with `providerFileInput`, as
//!    Reprobuild's own fixtures read their data files);
//! 3. runs `repro build` there and takes the declared outputs of the actions
//!    it ran;
//! 4. asks `repro cache key` for every action's key document, normalizes it
//!    ([`crate::keys`]), and stores it beside the outputs under
//!    [`KEYS_DIR`], so the entry carries what explains its identity;
//! 5. reports as the repository's configuration the one it was given plus
//!    the signature of every action's key (`reprobuild.actions`), so the
//!    entry's identity changes whenever Reprobuild's key for any action of
//!    the project does, and never when only the checkout's path changes
//!    (unless the project's keys depend on the path).
//!
//! `explain` takes the explanation of why two entries of a repository differ
//! from `repro cache explain` over their stored key documents: the cause
//! (`flag`, `define`, `toolchain`, `dependency`, `input`, …) is Reprobuild's
//! (RBC4), not this crate's.

use crate::keys;
use crate::repro::ReproCli;
use ah_cache_algebra::digest::{copy_tree, hex_sha256};
use ah_cache_algebra::protocol::Difference;
use ah_cache_algebra::reference::{BuildOutcome, BuildRequest, Builder, EntryRef};
use ah_process_output::ReliableOutput;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The name the backend reports and its entries are keyed by.
pub const NAME: &str = "reprobuild";

/// The builder's identity, part of every entry key.
pub const BUILDER_ID: &str = "reprobuild-cache@1";

/// The file, at a project's root in the backend's working copy, holding the
/// configuration Agent Harbor passed (a JSON object).
pub const CONFIGURATION_FILE: &str = "ah-configuration.json";

/// Where an entry stores its normalized key documents, relative to the
/// repository's outputs.
pub const KEYS_DIR: &str = ".reprobuild/keys";

/// The member of the reported configuration that holds the key signatures.
/// A configuration that already has it is refused: it would be overwritten.
pub const REPORTED_KEY: &str = "reprobuild";

/// Builds repositories as Reprobuild projects.
#[derive(Clone, Debug)]
pub struct ReproBuilder {
    repro: ReproCli,
    work_root: PathBuf,
    action_cache: PathBuf,
}

fn io(context: impl std::fmt::Display, error: impl std::fmt::Display) -> String {
    format!("{context}: {error}")
}

impl ReproBuilder {
    /// A builder running `repro`, with its working copies under `work_root`
    /// and its action cache at `action_cache` (both owned by the backend).
    pub fn new(repro: ReproCli, work_root: PathBuf, action_cache: PathBuf) -> Self {
        Self {
            repro,
            work_root,
            action_cache,
        }
    }

    /// The `repro` it runs.
    pub fn repro(&self) -> &ReproCli {
        &self.repro
    }

    /// The working copy of repository `id` for a layout at `workspace_root`.
    pub fn work_dir(&self, workspace_root: &Path, id: &str) -> Result<PathBuf, String> {
        if id.is_empty() || id == "." || id == ".." || id.contains(['/', '\\']) {
            return Err(format!("{id:?} is not a repository id"));
        }
        let place = hex_sha256(workspace_root.display().to_string().as_bytes());
        Ok(self.work_root.join(&place[..16]).join(id))
    }

    /// Bring the member's tree at `source` into `work` the way an update of
    /// a checkout would: every file of the source is put in place, a file
    /// the previous sync put there that the source no longer has is removed,
    /// and everything else stays (the build's own state, `.repro`, and the
    /// files its provider generated, which Reprobuild's cached graph expects
    /// to find where they were written). Then write the configuration file.
    fn sync(
        &self,
        source: &Path,
        work: &Path,
        configuration: &Map<String, Value>,
    ) -> Result<(), String> {
        std::fs::create_dir_all(work).map_err(|e| io(work.display(), e))?;
        let manifest_path = work.join(".repro").join(SYNCED_MANIFEST);
        let previous: BTreeSet<String> = match std::fs::read_to_string(&manifest_path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| io(manifest_path.display(), e))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
            Err(e) => return Err(io(manifest_path.display(), e)),
        };
        let mut current = BTreeSet::new();
        list_files(source, source, &mut current).map_err(|e| io(source.display(), e))?;
        for gone in previous.difference(&current) {
            let path = work.join(gone);
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(path.display(), e)),
            }
        }
        for relative in &current {
            copy_entry(&source.join(relative), &work.join(relative))
                .map_err(|e| io(source.join(relative).display(), e))?;
        }
        if let Some(parent) = manifest_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
        }
        std::fs::write(
            &manifest_path,
            serde_json::to_string(&current).map_err(|e| e.to_string())?,
        )
        .map_err(|e| io(manifest_path.display(), e))?;
        let text = serde_json::to_string_pretty(configuration).map_err(|e| e.to_string())?;
        std::fs::write(work.join(CONFIGURATION_FILE), format!("{text}\n"))
            .map_err(|e| io(work.join(CONFIGURATION_FILE).display(), e))?;
        if !work.join(".git").exists() {
            // The engine names a repository root by walking up to the
            // nearest `.git`; the copy is its own repository.
            for args in [
                vec!["init", "-q"],
                vec!["add", "-A"],
                vec![
                    "-c",
                    "user.email=ah-cache@localhost",
                    "-c",
                    "user.name=ah-cache",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    "working copy",
                ],
            ] {
                git(work, &args)?;
            }
        }
        Ok(())
    }

    /// Build the member `id` and write its outputs and key documents to
    /// `outputs`. Returns the signature of every action's key.
    fn build_member(
        &self,
        id: &str,
        source: &Path,
        work: &Path,
        configuration: &Map<String, Value>,
        outputs: &Path,
    ) -> Result<Map<String, Value>, String> {
        self.sync(source, work, configuration)?;
        // The engine prints canonical paths; the copy's own is the one
        // documents and reports are read against.
        let work = std::fs::canonicalize(work).map_err(|e| io(work.display(), e))?;
        let report = work.join(".repro").join("ah-build-report.json");
        if let Some(parent) = report.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
        }
        let built = self
            .repro
            .build(&work, &self.action_cache, &report)
            .map_err(|e| format!("{id} is not built: {e}"))?;
        if built.is_empty() {
            return Err(format!(
                "{id}: the build ran no action, so there is nothing to cache"
            ));
        }
        let member_outputs = outputs.join(id);
        let keys_dir = member_outputs.join(KEYS_DIR);
        std::fs::create_dir_all(&keys_dir).map_err(|e| io(keys_dir.display(), e))?;
        let mut signatures = Map::new();
        for action in &built {
            let document = self
                .repro
                .key(&work, &action.id, &self.action_cache)
                .map_err(|e| format!("{id}: {e}"))?;
            let document = keys::normalize(&document, &work);
            signatures.insert(
                action.id.clone(),
                keys::signature(&document)
                    .map_err(|e| format!("{id}: action {}: {e}", action.id))?,
            );
            let text = serde_json::to_string_pretty(&document).map_err(|e| e.to_string())?;
            let path = keys_dir.join(keys::file_name(&action.id));
            std::fs::write(&path, format!("{text}\n")).map_err(|e| io(path.display(), e))?;
            for output in &action.outputs {
                let relative = output.strip_prefix(&work).map_err(|_| {
                    format!(
                        "{id}: action {} declares the output {}, outside the project",
                        action.id,
                        output.display()
                    )
                })?;
                copy_output(output, &member_outputs.join(relative))
                    .map_err(|e| format!("{id}: action {}: {e}", action.id))?;
            }
        }
        Ok(signatures)
    }
}

/// The file, inside a working copy's `.repro`, listing the files the last sync
/// put there.
const SYNCED_MANIFEST: &str = "ah-synced-files.json";

/// Every file and symlink of `dir` (relative to `root`, `/`-separated),
/// without `.git` and `.repro` directories.
fn list_files(root: &Path, dir: &Path, found: &mut BTreeSet<String>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if entry.file_name() == ".git" || entry.file_name() == ".repro" {
                continue;
            }
            list_files(root, &path, found)?;
        } else {
            let relative = path
                .strip_prefix(root)
                .map_err(std::io::Error::other)?
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            found.insert(relative);
        }
    }
    Ok(())
}

/// Put the file or symlink `from` at `to`, replacing what is there.
fn copy_entry(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::symlink_metadata(to).is_ok() {
        std::fs::remove_file(to)?;
    }
    if std::fs::symlink_metadata(from)?.file_type().is_symlink() {
        copy_symlink(&std::fs::read_link(from)?, to)
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

#[cfg(unix)]
fn copy_symlink(target: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, to)
}

#[cfg(not(unix))]
fn copy_symlink(_target: &Path, to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(format!(
        "{}: symlinks are not supported on this platform",
        to.display()
    )))
}

/// Run `git` in `dir`.
fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new("git");
    command.current_dir(dir).args(args).stdin(Stdio::null());
    for variable in ah_reprobuild_materializer::repro::REDIRECTING_VARIABLES {
        command.env_remove(variable);
    }
    let output = command.reliable_output().map_err(|e| io("cannot run git", e))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed in {} ({}): {}",
            args.join(" "),
            dir.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Copy one declared output (a file, or a directory tree) into the entry.
fn copy_output(from: &Path, to: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(from).map_err(|e| {
        format!(
            "the declared output {} was not written: {e}",
            from.display()
        )
    })?;
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
    }
    if metadata.is_dir() {
        copy_tree(from, to, &[]).map_err(|e| io(from.display(), e))
    } else {
        std::fs::copy(from, to).map(|_| ()).map_err(|e| io(from.display(), e))
    }
}

/// An exclusive lock on the working copies, held while a build runs in them:
/// two requests of one backend store never build in one copy at once.
struct WorkLock(std::fs::File);

impl WorkLock {
    fn take(work_root: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(work_root).map_err(|e| io(work_root.display(), e))?;
        let path = work_root.join("lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| io(path.display(), e))?;
        file.lock().map_err(|e| io(path.display(), e))?;
        Ok(Self(file))
    }
}

impl Drop for WorkLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Builder for ReproBuilder {
    fn id(&self) -> String {
        BUILDER_ID.to_string()
    }

    fn build(&self, request: &BuildRequest<'_>, outputs: &Path) -> Result<BuildOutcome, String> {
        if request.configuration.contains_key(REPORTED_KEY) {
            return Err(format!(
                "the configuration has a {REPORTED_KEY:?} member, which the Reprobuild backend \
                 reports its key signatures under"
            ));
        }
        let _lock = WorkLock::take(&self.work_root)?;
        let mut outcome = BuildOutcome::default();
        for (id, member) in request.members {
            let source = request.workspace_root.join(&member.path);
            let work = self.work_dir(request.workspace_root, id)?;
            let signatures =
                self.build_member(id, &source, &work, request.configuration, outputs)?;
            let mut configuration = request.configuration.clone();
            configuration.insert(REPORTED_KEY.to_string(), json!({ "actions": signatures }));
            outcome.configurations.insert(id.clone(), configuration);
        }
        Ok(outcome)
    }

    fn explain(
        &self,
        left: &EntryRef<'_>,
        right: &EntryRef<'_>,
    ) -> Result<Vec<Difference>, String> {
        let mut differences = Vec::new();
        let shared: BTreeSet<&String> = left
            .manifest
            .members
            .keys()
            .filter(|id| right.manifest.members.contains_key(*id))
            .collect();
        for id in shared {
            match self.explain_repository(id, &left.outputs.join(id), &right.outputs.join(id)) {
                Ok(found) => differences.extend(found),
                // An explanation that cannot be had (the entry's documents
                // are gone, `repro` is not here) is said, not hidden: the
                // entries differ anyway, and the backend's own differences
                // stand beside this one.
                Err(reason) => differences.push(Difference {
                    input: format!("{NAME}.explanation-unavailable"),
                    repository: Some(id.clone()),
                    left: Value::Null,
                    right: Value::String(reason),
                }),
            }
        }
        Ok(differences)
    }
}

impl ReproBuilder {
    /// `repro cache explain` over the key documents two entries hold for
    /// repository `id`, one [`Difference`] per cause.
    fn explain_repository(
        &self,
        id: &str,
        left: &Path,
        right: &Path,
    ) -> Result<Vec<Difference>, String> {
        let names = |dir: &Path| -> Result<BTreeSet<String>, String> {
            let keys = dir.join(KEYS_DIR);
            let mut names = BTreeSet::new();
            for entry in std::fs::read_dir(&keys).map_err(|e| io(keys.display(), e))? {
                let entry = entry.map_err(|e| io(keys.display(), e))?;
                names.insert(entry.file_name().to_string_lossy().into_owned());
            }
            Ok(names)
        };
        let (left_names, right_names) = (names(left)?, names(right)?);
        let mut differences = Vec::new();
        for name in left_names.symmetric_difference(&right_names) {
            let action = name.trim_end_matches(".json").to_string();
            let (l, r) = if left_names.contains(name) {
                (Value::String(action), Value::Null)
            } else {
                (Value::Null, Value::String(action))
            };
            differences.push(Difference {
                input: format!("{NAME}.action"),
                repository: Some(id.to_string()),
                left: l,
                right: r,
            });
        }
        for name in left_names.intersection(&right_names) {
            let (a, b) = (
                left.join(KEYS_DIR).join(name),
                right.join(KEYS_DIR).join(name),
            );
            let (bytes_a, bytes_b) = (
                std::fs::read(&a).map_err(|e| io(a.display(), e))?,
                std::fs::read(&b).map_err(|e| io(b.display(), e))?,
            );
            if bytes_a == bytes_b {
                continue;
            }
            let explanation = self.repro.explain(&a, &b, &self.action_cache)?;
            for cause in explanation.get("causes").and_then(Value::as_array).into_iter().flatten() {
                let kind = cause.get("kind").and_then(Value::as_str).unwrap_or("unknown");
                let subject = cause.get("subject").cloned().unwrap_or(Value::Null);
                let side = |name: &str| {
                    json!({
                        "action": name_to_action(name_of(&a)),
                        "subject": subject,
                        "value": cause.get(name).cloned().unwrap_or(Value::Null),
                    })
                };
                differences.push(Difference {
                    input: format!("{NAME}.{kind}"),
                    repository: Some(id.to_string()),
                    left: side("a"),
                    right: side("b"),
                });
            }
            if explanation.get("causes").and_then(Value::as_array).is_none_or(Vec::is_empty) {
                // The documents differ but Reprobuild names no cause: say
                // what it did say, never nothing.
                differences.push(Difference {
                    input: format!("{NAME}.key"),
                    repository: Some(id.to_string()),
                    left: json!({"action": name_to_action(name_of(&a)),
                                 "verdict": explanation.get("verdict").cloned()}),
                    right: Value::Null,
                });
            }
        }
        Ok(differences)
    }
}

fn name_of(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or_default()
}

fn name_to_action(file_name: &str) -> String {
    file_name.trim_end_matches(".json").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builder(root: &Path) -> ReproBuilder {
        ReproBuilder::new(
            ReproCli::new("repro", &root.join("repro-store")).expect("repro"),
            root.join("work"),
            root.join("action-cache"),
        )
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, text).expect("file");
    }

    #[test]
    fn the_work_directory_is_a_function_of_the_layout_and_the_repository() {
        let root = tempfile::tempdir().expect("dir");
        let builder = builder(root.path());
        let one = builder.work_dir(Path::new("/a/ws"), "lib").expect("dir");
        assert_eq!(
            one,
            builder.work_dir(Path::new("/a/ws"), "lib").expect("dir")
        );
        assert_ne!(
            one,
            builder.work_dir(Path::new("/b/ws"), "lib").expect("dir")
        );
        assert_ne!(
            one,
            builder.work_dir(Path::new("/a/ws"), "app").expect("dir")
        );
        for id in ["", ".", "..", "a/b", "a\\b"] {
            assert!(builder.work_dir(Path::new("/a/ws"), id).is_err(), "{id:?}");
        }
    }

    /// A sync is an update of a checkout: new and changed files arrive, a
    /// file the source dropped goes, and what the build made in the working
    /// copy (its `.repro` state and the files its provider generated) stays,
    /// because Reprobuild's cached graph expects to find it where it wrote it.
    #[test]
    fn a_sync_updates_the_copy_and_keeps_what_the_build_made() {
        let root = tempfile::tempdir().expect("dir");
        let builder = builder(root.path());
        let (source, work) = (root.path().join("source"), root.path().join("copy"));
        write(&source.join("src/lib.c"), "one");
        write(&source.join("old.txt"), "old");
        write(&source.join(".git/config"), "not copied");
        let configuration: Map<String, Value> =
            serde_json::from_value(json!({"defines": ["A"]})).expect("configuration");
        builder.sync(&source, &work, &configuration).expect("first sync");
        assert_eq!(
            std::fs::read_to_string(work.join("src/lib.c")).unwrap(),
            "one"
        );
        assert!(work.join(CONFIGURATION_FILE).is_file());
        assert!(
            work.join(".git").is_dir(),
            "the copy is a repository of its own"
        );
        assert!(
            std::fs::read_to_string(work.join(".git/config")).unwrap() != "not copied",
            "the source's .git is not copied over the copy's"
        );

        // The build makes state and a generated file; the source moves on.
        write(&work.join(".repro/graph-cache"), "state");
        write(&work.join("gen/checkout.h"), "generated");
        write(&source.join("src/lib.c"), "two");
        std::fs::remove_file(source.join("old.txt")).expect("remove");
        write(&source.join("added/new.txt"), "new");
        builder.sync(&source, &work, &configuration).expect("second sync");

        assert_eq!(
            std::fs::read_to_string(work.join("src/lib.c")).unwrap(),
            "two"
        );
        assert!(!work.join("old.txt").exists(), "a dropped file goes");
        assert!(work.join("added/new.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(work.join(".repro/graph-cache")).unwrap(),
            "state"
        );
        assert_eq!(
            std::fs::read_to_string(work.join("gen/checkout.h")).unwrap(),
            "generated"
        );
    }

    #[test]
    fn a_configuration_that_uses_the_reported_member_is_refused() {
        let root = tempfile::tempdir().expect("dir");
        let builder = builder(root.path());
        let members = std::collections::BTreeMap::new();
        let toolchain = std::collections::BTreeMap::new();
        let configuration: Map<String, Value> =
            serde_json::from_value(json!({ REPORTED_KEY: 1 })).expect("configuration");
        let scratch = tempfile::tempdir().expect("scratch");
        let error = builder
            .build(
                &BuildRequest {
                    workspace_root: root.path(),
                    members: &members,
                    configuration: &configuration,
                    toolchain: &toolchain,
                    scratch: scratch.path(),
                },
                scratch.path(),
            )
            .expect_err("refused");
        assert!(error.contains("reprobuild"), "{error}");
    }
}
