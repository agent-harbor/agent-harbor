// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Builders: what actually builds a selection for the reference backends.
//!
//! The backends key, store, combine, contract and transport build outputs;
//! they never decide what a build is. A [`Builder`] does, and reports per
//! repository the configuration it actually built with, so a build system
//! that resolves its own settings (Cargo's feature unification) decides the
//! keys, and therefore whether two builds of a library are interchangeable
//! (NSP-AREQ4).

use crate::digest::{canonical_hex, copy_tree};
use crate::protocol::{Difference, Member};
use crate::reference::store::EntryManifest;
use ah_process_output::ReliableOutput;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What a builder is asked to build.
pub struct BuildRequest<'a> {
    /// Absolute path of the materialized layout.
    pub workspace_root: &'a Path,
    /// The selection.
    pub members: &'a BTreeMap<String, Member>,
    /// The configuration Agent Harbor passed through.
    pub configuration: &'a Map<String, Value>,
    /// Toolchain identities.
    pub toolchain: &'a BTreeMap<String, String>,
    /// An empty directory the builder may use for anything; removed after.
    pub scratch: &'a Path,
}

/// What a build reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildOutcome {
    /// Per repository of the selection, the configuration it was built with:
    /// the configuration passed in, plus whatever the build system resolved
    /// for that repository (`features`, …). A composable backend keys each
    /// repository's entry by it.
    pub configurations: BTreeMap<String, Map<String, Value>>,
}

/// A build of a selection into an outputs directory.
///
/// For a composable backend the builder writes each repository's outputs
/// under `outputs/<repository id>/` and nothing else at the top level; a
/// whole-workspace backend stores `outputs` as it is.
pub trait Builder: Send + Sync {
    /// The builder's identity (name and version): part of every key.
    fn id(&self) -> String;
    /// Build `request` into `outputs` (an empty directory).
    fn build(&self, request: &BuildRequest<'_>, outputs: &Path) -> Result<BuildOutcome, String>;

    /// What the build system itself can say about why two entries differ,
    /// beyond the inputs the backend compares (tenant, toolchain, revision,
    /// path, configuration keys): a build system with its own account of
    /// why two keys differ (Reprobuild's key-difference output) gives it
    /// here, and `compatible` reports it with the backend's own. `left` and
    /// `right` are entries the store holds, with the directories holding
    /// their outputs. The default says nothing more.
    fn explain(
        &self,
        _left: &EntryRef<'_>,
        _right: &EntryRef<'_>,
    ) -> Result<Vec<Difference>, String> {
        Ok(Vec::new())
    }
}

/// A stored entry, as [`Builder::explain`] is given it.
pub struct EntryRef<'a> {
    /// The entry's manifest.
    pub manifest: &'a EntryManifest,
    /// The directory holding its outputs.
    pub outputs: PathBuf,
}

/// The file, in the root of each repository's outputs, in which
/// [`SyntheticBuilder`] names what it built with.
pub const SYNTHETIC_BUILD_INFO: &str = ".ah-synthetic-build.json";

/// A deterministic builder for tests and the conformance fixture: each
/// repository's outputs are a copy of its sources, laid out as the
/// repository is (so a marker planted in a directory of a repository is in
/// every byte derived from it, at the same relative path), and
/// [`SYNTHETIC_BUILD_INFO`] in their root naming the revision, configuration
/// and toolchain it was built with.
///
/// The outputs mirror the repository's tree, as the production builder's
/// (`RepositoryRecipeBuilder`) do, because `contract`'s `paths` (schema
/// revision 2) keeps the cone of directories of the repository: the reference
/// backend cuts an entry's outputs by those directories, and the conformance
/// suite checks the cut by the markers of the fixture's directories.
#[derive(Clone, Debug, Default)]
pub struct SyntheticBuilder;

impl Builder for SyntheticBuilder {
    fn id(&self) -> String {
        // `@2`: the outputs mirror the repository's tree (`@1` kept them
        // under `sources/`); a store keyed by the old layout holds other
        // contents under the same inputs, so the builder's id changes.
        "synthetic@2".to_string()
    }

    fn build(&self, request: &BuildRequest<'_>, outputs: &Path) -> Result<BuildOutcome, String> {
        let mut outcome = BuildOutcome::default();
        for (id, member) in request.members {
            let source = request.workspace_root.join(&member.path);
            let target = outputs.join(id);
            copy_tree(&source, &target, &[".git"])
                .map_err(|error| format!("{}: {error}", source.display()))?;
            let info = serde_json::json!({
                "repository": id,
                "revision": member.revision,
                "configuration": request.configuration,
                "toolchain": request.toolchain,
                "configuration_digest": canonical_hex(request.configuration)?,
            });
            let text = serde_json::to_string_pretty(&info).map_err(|error| error.to_string())?;
            std::fs::write(target.join(SYNTHETIC_BUILD_INFO), text)
                .map_err(|error| format!("{}: {error}", target.display()))?;
            outcome.configurations.insert(id.clone(), request.configuration.clone());
        }
        Ok(outcome)
    }
}

/// The whole-workspace default backend's builder: copy the selected
/// repositories into the outputs at their layout paths and run the recipe's
/// `commands` (`configuration.commands`, each an argv) there, in order, with
/// `configuration.environment` added to the inherited environment. The
/// artifact is the built layout. A failing command fails the build with its
/// status and stderr.
#[derive(Clone, Debug, Default)]
pub struct RecipeBuilder;

impl RecipeBuilder {
    fn commands(configuration: &Map<String, Value>) -> Result<Vec<Vec<String>>, String> {
        let Some(commands) = configuration.get("commands") else {
            return Ok(Vec::new());
        };
        serde_json::from_value(commands.clone())
            .map_err(|error| format!("configuration.commands is not a list of argv: {error}"))
    }

    fn environment(configuration: &Map<String, Value>) -> Result<BTreeMap<String, String>, String> {
        let Some(environment) = configuration.get("environment") else {
            return Ok(BTreeMap::new());
        };
        serde_json::from_value(environment.clone())
            .map_err(|error| format!("configuration.environment is not a string map: {error}"))
    }
}

impl Builder for RecipeBuilder {
    fn id(&self) -> String {
        "recipe@1".to_string()
    }

    fn build(&self, request: &BuildRequest<'_>, outputs: &Path) -> Result<BuildOutcome, String> {
        let commands = Self::commands(request.configuration)?;
        let environment = Self::environment(request.configuration)?;
        for member in request.members.values() {
            let source = request.workspace_root.join(&member.path);
            copy_tree(&source, &outputs.join(&member.path), &[".git"])
                .map_err(|error| format!("{}: {error}", source.display()))?;
        }
        for argv in &commands {
            let Some((program, args)) = argv.split_first() else {
                return Err("configuration.commands holds an empty argv".to_string());
            };
            let output = Command::new(program)
                .args(args)
                .current_dir(outputs)
                .envs(&environment)
                .reliable_output()
                .map_err(|error| format!("cannot run {program}: {error}"))?;
            if !output.status.success() {
                return Err(format!(
                    "{argv:?} failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
        }
        Ok(BuildOutcome {
            configurations: request
                .members
                .keys()
                .map(|id| (id.clone(), request.configuration.clone()))
                .collect(),
        })
    }
}
