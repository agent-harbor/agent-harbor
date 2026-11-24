// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The backends Agent Harbor ships (`specs/Named-Starting-Points.md`
//! § "Cache algebra" → "Backends Agent Harbor ships").
//!
//! [`StoreBackend`] keeps build outputs in a [`Store`] as entries keyed by
//! their inputs; the build itself is a [`Builder`]. In
//! [`CacheMode::WholeWorkspace`] (the default, [`StoreBackend::default_backend`])
//! an artifact is one entry over the exact selection, keyed by the members,
//! the configuration, the toolchain, the tenant and the builder; there is no
//! `combine` and `contract` answers "rebuild". In [`CacheMode::Composable`]
//! (the reference backend) every repository is its own entry, keyed by that
//! repository's member and the configuration the builder reports for it, and
//! an artifact over several repositories is the set of their entries.
//!
//! [`Fault`] turns a composable backend into one of the deliberately broken
//! backends the conformance suite must reject. Each fault changes exactly one
//! rule and nothing else.

pub mod builder;
pub mod bundle;
pub mod store;

pub use builder::{BuildOutcome, BuildRequest, Builder, EntryRef, RecipeBuilder, SyntheticBuilder};
pub use store::{ArtifactManifest, EntryManifest, Store};

use crate::backend::CacheBackend;
use crate::digest::{canonical_hex, safe_relative_path};
use crate::protocol::{
    Artifact, ArtifactPart, BackendDescription, BundleBackend, BundleManifest, CacheMode,
    CombineParams, Compatibility, CompatibleParams, ContractOutcome, ContractParams, ContractPaths,
    Difference, ErrorCode, ExportParams, ExportResult, ImportParams, ImportResult, InspectParams,
    Member, PROTOCOL_VERSION, ProduceParams, ProtocolError, SCHEMA_VERSION,
};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A deliberate fault, for the conformance suite's negative controls
/// (`specs/Named-Starting-Points.md` § "Conformance suite"). Never used
/// outside tests and the conformance tooling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fault {
    /// The identity of a combined artifact is taken over its entries in the
    /// order they were given instead of as a set.
    OrderDependentCombine,
    /// `contract` (without `paths`) returns the artifact unchanged, keeping
    /// the excluded repositories' entries.
    ContractKeepsExcluded,
    /// Entry identities are computed as if the configuration were empty.
    IdentityOmitsConfiguration,
    /// `export` writes every artifact of the store into the bundle, not only
    /// the requested ones.
    ExportIncludesUnrequested,
    /// `contract` with `paths` (schema revision 2) mints the cut entry's own
    /// identity but copies the whole entry, every directory of the repository
    /// with it.
    PathsCutKeepsEverything,
    /// `inspect` (schema revision 3) reads a bundle without comparing it
    /// with the digest it is given.
    InspectSkipsDigest,
    /// `export` with `delivery` (schema revision 3) writes a plain bundle of
    /// the artifacts instead of refusing with `delivery-unsupported`.
    DeliveryAnswersPlainBundle,
}

impl Fault {
    /// Every fault.
    pub const ALL: [Fault; 7] = [
        Fault::OrderDependentCombine,
        Fault::ContractKeepsExcluded,
        Fault::IdentityOmitsConfiguration,
        Fault::ExportIncludesUnrequested,
        Fault::PathsCutKeepsEverything,
        Fault::InspectSkipsDigest,
        Fault::DeliveryAnswersPlainBundle,
    ];

    /// The command-line spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Fault::OrderDependentCombine => "order-dependent-combine",
            Fault::ContractKeepsExcluded => "contract-keeps-excluded",
            Fault::IdentityOmitsConfiguration => "identity-omits-configuration",
            Fault::ExportIncludesUnrequested => "export-includes-unrequested",
            Fault::PathsCutKeepsEverything => "paths-cut-keeps-everything",
            Fault::InspectSkipsDigest => "inspect-skips-digest",
            Fault::DeliveryAnswersPlainBundle => "delivery-answers-plain-bundle",
        }
    }

    /// The fault spelled `name`.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|fault| fault.as_str() == name)
    }
}

/// The key material of an entry identity. A private type, so nothing else can
/// enter a key without changing this module.
#[derive(Serialize)]
struct EntryKey<'a> {
    version: u32,
    backend: &'a str,
    builder: &'a str,
    tenant: &'a str,
    toolchain: &'a BTreeMap<String, String>,
    members: &'a BTreeMap<String, Member>,
    configuration: &'a Map<String, Value>,
    /// Only for a path-contracted entry, so a built entry's identity is
    /// what it was before path contraction existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    derived_from: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    paths: Option<&'a Vec<String>>,
}

/// A backend over a [`Store`] and a [`Builder`].
pub struct StoreBackend {
    mode: CacheMode,
    store: Store,
    builder: Box<dyn Builder>,
    fault: Option<Fault>,
    /// The name `describe` reports and every entry key carries.
    name: String,
}

/// The name a whole-workspace store backend reports.
pub const WHOLE_WORKSPACE_NAME: &str = "ah-whole-workspace";
/// The name a composable store backend reports.
pub const COMPOSABLE_NAME: &str = "ah-composable-reference";

fn invalid(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::InvalidRequest, message)
}

fn internal(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Internal, message)
}

impl StoreBackend {
    /// A whole-workspace backend over the store at `store`.
    pub fn whole_workspace(
        store: impl Into<PathBuf>,
        builder: Box<dyn Builder>,
    ) -> Result<Self, ProtocolError> {
        Ok(Self {
            mode: CacheMode::WholeWorkspace,
            store: Store::open(store)?,
            builder,
            fault: None,
            name: WHOLE_WORKSPACE_NAME.to_string(),
        })
    }

    /// The default backend: whole-workspace, building with the recipe
    /// ([`RecipeBuilder`]).
    pub fn default_backend(store: impl Into<PathBuf>) -> Result<Self, ProtocolError> {
        Self::whole_workspace(store, Box::new(RecipeBuilder))
    }

    /// A composable backend over the store at `store`.
    pub fn composable(
        store: impl Into<PathBuf>,
        builder: Box<dyn Builder>,
    ) -> Result<Self, ProtocolError> {
        Ok(Self {
            mode: CacheMode::Composable,
            store: Store::open(store)?,
            builder,
            fault: None,
            name: COMPOSABLE_NAME.to_string(),
        })
    }

    /// The same backend with `fault` (see [`Fault`]).
    pub fn with_fault(mut self, fault: Option<Fault>) -> Self {
        self.fault = fault;
        self
    }

    /// The same backend under another name: a backend of another project
    /// (the Reprobuild backend) reuses the store, the identities and the
    /// laws and brings its own [`Builder`], and reports and keys itself by
    /// its own name. A bundle written under one name is refused by a backend
    /// of another (`bundle-invalid`).
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// The store.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The declared mode.
    pub fn mode(&self) -> CacheMode {
        self.mode
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn has(&self, fault: Fault) -> bool {
        self.fault == Some(fault)
    }

    /// The identity of an entry with these inputs.
    fn entry_identity(&self, manifest: &EntryManifest) -> Result<String, ProtocolError> {
        let empty = Map::new();
        let configuration = if self.has(Fault::IdentityOmitsConfiguration) {
            &empty
        } else {
            &manifest.configuration
        };
        let key = EntryKey {
            version: 1,
            backend: self.name(),
            builder: &manifest.builder,
            tenant: &manifest.tenant,
            toolchain: &manifest.toolchain,
            members: &manifest.members,
            configuration,
            derived_from: manifest.derived_from.as_ref(),
            paths: manifest.paths.as_ref(),
        };
        let prefix = match self.mode {
            CacheMode::WholeWorkspace => "caw1-",
            CacheMode::Composable => "cae1-",
        };
        canonical_hex(&key)
            .map(|hex| format!("{prefix}{hex}"))
            .map_err(|error| invalid(format!("the inputs have no canonical form: {error}")))
    }

    /// The identity of an artifact made of `entries`: the entry's own for
    /// one entry, else the digest of the set of entries.
    fn artifact_identity(&self, entries: &[String]) -> Result<String, ProtocolError> {
        if let [only] = entries {
            return Ok(only.clone());
        }
        let mut entries = entries.to_vec();
        if !self.has(Fault::OrderDependentCombine) {
            entries.sort();
        }
        canonical_hex(&serde_json::json!({ "version": 1, "entries": entries }))
            .map(|hex| format!("cac1-{hex}"))
            .map_err(internal)
    }

    /// The artifact manifest of `entries` (deduplicated, sorted unless the
    /// order-dependent fault is set), published.
    fn publish_artifact(&self, mut entries: Vec<String>) -> Result<Artifact, ProtocolError> {
        let mut seen = BTreeSet::new();
        entries.retain(|entry| seen.insert(entry.clone()));
        if !self.has(Fault::OrderDependentCombine) {
            entries.sort();
        }
        let manifest = ArtifactManifest {
            identity: self.artifact_identity(&entries)?,
            entries,
        };
        self.put_manifest(&manifest)?;
        self.wire_artifact(&manifest)
    }

    /// Publish `manifest`, and each of its entries as an artifact of its
    /// own: the parents a combined artifact reports are artifacts that
    /// `compatible`, `combine`, `contract` and `export` accept.
    fn put_manifest(&self, manifest: &ArtifactManifest) -> Result<(), ProtocolError> {
        if manifest.entries.len() > 1 {
            for entry in &manifest.entries {
                self.store.put_artifact(&ArtifactManifest {
                    identity: entry.clone(),
                    entries: vec![entry.clone()],
                })?;
            }
        }
        self.store.put_artifact(manifest)
    }

    /// The wire form of `manifest`.
    fn wire_artifact(&self, manifest: &ArtifactManifest) -> Result<Artifact, ProtocolError> {
        let entries = self.entries_of(manifest)?;
        let mut members = BTreeMap::new();
        for entry in &entries {
            members.extend(entry.members.clone());
        }
        let (content_digest, parents) = if let [only] = entries.as_slice() {
            (only.content_digest.clone(), Vec::new())
        } else {
            let mut parts: Vec<ArtifactPart> = entries
                .iter()
                .map(|entry| ArtifactPart {
                    identity: entry.identity.clone(),
                    members: entry.members.clone(),
                    content_digest: entry.content_digest.clone(),
                })
                .collect();
            parts.sort();
            let digest = crate::digest::canonical_address(
                &parts
                    .iter()
                    .map(|part| (&part.identity, &part.content_digest))
                    .collect::<Vec<_>>(),
            )
            .map_err(internal)?;
            (digest, parts)
        };
        Ok(Artifact {
            identity: manifest.identity.clone(),
            members,
            content_digest,
            parents,
        })
    }

    fn entries_of(&self, manifest: &ArtifactManifest) -> Result<Vec<EntryManifest>, ProtocolError> {
        manifest.entries.iter().map(|identity| self.store.entry(identity)).collect()
    }

    fn check_produce(&self, params: &ProduceParams) -> Result<PathBuf, ProtocolError> {
        if params.members.is_empty() {
            return Err(invalid("produce needs at least one member"));
        }
        for (id, member) in &params.members {
            if !safe_relative_path(&member.path) {
                return Err(invalid(format!(
                    "the path {:?} of {id} is not a safe relative path",
                    member.path
                )));
            }
        }
        let root = PathBuf::from(&params.workspace_root);
        if !root.is_absolute() || !root.is_dir() {
            return Err(invalid(format!(
                "workspace_root {} is not an absolute directory",
                params.workspace_root
            )));
        }
        for (id, member) in &params.members {
            if !root.join(&member.path).is_dir() {
                return Err(invalid(format!(
                    "{id} is not at {} under the workspace root",
                    member.path
                )));
            }
        }
        Ok(root)
    }

    fn build(
        &self,
        params: &ProduceParams,
        root: &Path,
        scratch: &Path,
    ) -> Result<(PathBuf, BuildOutcome), ProtocolError> {
        let outputs = scratch.join("outputs");
        let work = scratch.join("work");
        for dir in [&outputs, &work] {
            std::fs::create_dir(dir)
                .map_err(|error| internal(format!("{}: {error}", dir.display())))?;
        }
        let request = BuildRequest {
            workspace_root: root,
            members: &params.members,
            configuration: &params.configuration,
            toolchain: &params.toolchain,
            scratch: &work,
        };
        let outcome = self
            .builder
            .build(&request, &outputs)
            .map_err(|message| ProtocolError::new(ErrorCode::BuildFailed, message))?;
        Ok((outputs, outcome))
    }

    fn produce_whole(&self, params: ProduceParams) -> Result<Artifact, ProtocolError> {
        let root = self.check_produce(&params)?;
        let mut manifest = EntryManifest {
            identity: String::new(),
            backend: self.name().to_string(),
            builder: self.builder.id(),
            tenant: params.tenant.clone(),
            members: params.members.clone(),
            configuration: params.configuration.clone(),
            toolchain: params.toolchain.clone(),
            content_digest: String::new(),
            derived_from: None,
            paths: None,
        };
        manifest.identity = self.entry_identity(&manifest)?;
        // The identity is known before building: an exact selection built
        // before is reused.
        if !self.store.has_entry(&manifest.identity) {
            let scratch = self.store.scratch()?;
            let (outputs, _) = self.build(&params, &root, scratch.path())?;
            self.store.put_entry(manifest.clone(), &outputs)?;
        }
        self.publish_artifact(vec![manifest.identity])
    }

    fn produce_composable(&self, params: ProduceParams) -> Result<Artifact, ProtocolError> {
        let root = self.check_produce(&params)?;
        let scratch = self.store.scratch()?;
        let (outputs, outcome) = self.build(&params, &root, scratch.path())?;
        // The builder must account for exactly the selection.
        let built: BTreeSet<String> = std::fs::read_dir(&outputs)
            .map_err(|error| internal(format!("{}: {error}", outputs.display())))?
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        let selected: BTreeSet<String> = params.members.keys().cloned().collect();
        if built != selected {
            return Err(ProtocolError::new(
                ErrorCode::BuildFailed,
                format!(
                    "the builder wrote outputs for {built:?}, not for the selection {selected:?}"
                ),
            ));
        }
        let mut entries = Vec::new();
        for (id, member) in &params.members {
            let configuration = outcome.configurations.get(id).cloned().ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::BuildFailed,
                    format!("the builder reported no configuration for {id}"),
                )
            })?;
            let mut manifest = EntryManifest {
                identity: String::new(),
                backend: self.name().to_string(),
                builder: self.builder.id(),
                tenant: params.tenant.clone(),
                members: BTreeMap::from([(id.clone(), member.clone())]),
                configuration,
                toolchain: params.toolchain.clone(),
                content_digest: String::new(),
                derived_from: None,
                paths: None,
            };
            manifest.identity = self.entry_identity(&manifest)?;
            let published = self.store.put_entry(manifest, &outputs.join(id))?;
            entries.push(published.identity);
        }
        // The canonical order (by identity), so that even a backend whose
        // combined identity depends on order (the order-dependent fault)
        // produces what a correct one does.
        entries.sort();
        self.publish_artifact(entries)
    }

    /// The builder's own account of why two entries differ. A builder that
    /// cannot give one (its tools are gone, its evidence is missing) adds
    /// nothing: the backend's own differences stand, and this is only ever
    /// additional detail, never the decision.
    fn builder_explanation(&self, left: &EntryManifest, right: &EntryManifest) -> Vec<Difference> {
        let refs = (
            EntryRef {
                manifest: left,
                outputs: self.store.entry_outputs(&left.identity),
            },
            EntryRef {
                manifest: right,
                outputs: self.store.entry_outputs(&right.identity),
            },
        );
        self.builder.explain(&refs.0, &refs.1).unwrap_or_default()
    }

    /// The entry of `entry` cut to the directories `keep` of its one
    /// repository (and, by Git's cone rule, the files directly in the
    /// repository's root and in each directory leading to a kept one): a new
    /// entry keyed by the entry it was cut from and `keep`. Only a composable
    /// entry (one repository) is cut.
    fn contract_entry_to_paths(
        &self,
        entry: &EntryManifest,
        keep: &[String],
    ) -> Result<String, ProtocolError> {
        if entry.members.len() != 1 {
            return Err(invalid(format!(
                "entry {} covers {} repositories; only a one-repository entry is cut to paths",
                entry.identity,
                entry.members.len()
            )));
        }
        // Cutting an already cut entry keys the result by the original.
        let source = entry.derived_from.clone().unwrap_or_else(|| entry.identity.clone());
        let original = self.store.entry(&source)?;
        let mut manifest = EntryManifest {
            identity: String::new(),
            content_digest: String::new(),
            derived_from: Some(source.clone()),
            paths: Some(keep.to_vec()),
            ..original
        };
        manifest.identity = self.entry_identity(&manifest)?;
        if !self.store.has_entry(&manifest.identity) {
            let scratch = self.store.scratch()?;
            let outputs = scratch.path().join("outputs");
            let cut = if self.has(Fault::PathsCutKeepsEverything) {
                crate::digest::copy_tree(&self.store.entry_outputs(&source), &outputs, &[])
            } else {
                copy_cone(&self.store.entry_outputs(&source), &outputs, keep)
            };
            cut.map_err(|error| internal(format!("cut {source} to {keep:?}: {error}")))?;
            self.store.put_entry(manifest.clone(), &outputs)?;
        }
        Ok(manifest.identity)
    }

    /// Every input on which `left` and `right` differ.
    fn differences(left: &EntryManifest, right: &EntryManifest) -> Vec<Difference> {
        let mut out = Vec::new();
        let mut push = |input: String, repository: Option<&String>, l: Value, r: Value| {
            if l != r {
                out.push(Difference {
                    input,
                    repository: repository.cloned(),
                    left: l,
                    right: r,
                });
            }
        };
        push(
            "tenant".into(),
            None,
            left.tenant.clone().into(),
            right.tenant.clone().into(),
        );
        push(
            "builder".into(),
            None,
            left.builder.clone().into(),
            right.builder.clone().into(),
        );
        let keys: BTreeSet<&String> = left.toolchain.keys().chain(right.toolchain.keys()).collect();
        for key in keys {
            push(
                format!("toolchain.{key}"),
                None,
                left.toolchain.get(key).cloned().map(Value::from).unwrap_or(Value::Null),
                right.toolchain.get(key).cloned().map(Value::from).unwrap_or(Value::Null),
            );
        }
        let left_ids: Vec<&String> = left.members.keys().collect();
        let right_ids: Vec<&String> = right.members.keys().collect();
        push(
            "selection".into(),
            None,
            serde_json::json!(left_ids),
            serde_json::json!(right_ids),
        );
        let single = |manifest: &EntryManifest| {
            (manifest.members.len() == 1)
                .then(|| manifest.members.keys().next().cloned())
                .flatten()
        };
        let repository = single(left).filter(|id| single(right).as_ref() == Some(id));
        for (id, l) in &left.members {
            if let Some(r) = right.members.get(id) {
                push(
                    "revision".into(),
                    Some(id),
                    l.revision.clone().into(),
                    r.revision.clone().into(),
                );
                push(
                    "path".into(),
                    Some(id),
                    l.path.clone().into(),
                    r.path.clone().into(),
                );
            }
        }
        // A path-contracted entry keeps part of its repository: it is not
        // interchangeable with the whole, or with another part.
        push(
            "paths".into(),
            repository.as_ref(),
            serde_json::json!(left.paths),
            serde_json::json!(right.paths),
        );
        let keys: BTreeSet<&String> =
            left.configuration.keys().chain(right.configuration.keys()).collect();
        for key in keys {
            push(
                format!("configuration.{key}"),
                repository.as_ref(),
                left.configuration.get(key).cloned().unwrap_or(Value::Null),
                right.configuration.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        out
    }

    /// Why the entries of `left` and `right` cannot be one composable
    /// artifact: a repository built two ways, or inputs every entry of one
    /// artifact must share (tenant, builder, toolchain).
    fn conflicts(&self, entries: &[EntryManifest]) -> Vec<Difference> {
        let mut out: Vec<Difference> = Vec::new();
        let Some(first) = entries.first() else {
            return out;
        };
        let mut add = |difference: Difference| {
            if !out.iter().any(|known| {
                known.input == difference.input && known.repository == difference.repository
            }) {
                out.push(difference);
            }
        };
        let mut by_repository: BTreeMap<&String, &EntryManifest> = BTreeMap::new();
        for entry in entries {
            for difference in Self::differences(first, entry) {
                if matches!(difference.input.as_str(), "tenant" | "builder")
                    || difference.input.starts_with("toolchain.")
                {
                    add(difference);
                }
            }
            for id in entry.members.keys() {
                match by_repository.get(id) {
                    Some(other) if other.identity != entry.identity => {
                        for mut difference in Self::differences(other, entry) {
                            if difference.input == "selection" {
                                continue;
                            }
                            difference.repository.get_or_insert_with(|| id.clone());
                            add(difference);
                        }
                        for mut difference in self.builder_explanation(other, entry) {
                            difference.repository.get_or_insert_with(|| id.clone());
                            add(difference);
                        }
                    }
                    Some(_) => {}
                    None => {
                        by_repository.insert(id, entry);
                    }
                }
            }
        }
        out
    }
}

impl StoreBackend {
    /// The backend's own validity check of a bundle whose digest was
    /// verified, before anything is unpacked: written by this backend, and
    /// every identity recomputed from the inputs it claims.
    fn check_bundle(&self, verified: &bundle::VerifiedBundle) -> Result<(), ProtocolError> {
        let bundle_invalid =
            |message: String| ProtocolError::new(ErrorCode::BundleInvalid, message);
        if verified.index.backend != self.name() {
            return Err(bundle_invalid(format!(
                "the bundle was written by {}, not {}",
                verified.index.backend,
                self.name()
            )));
        }
        // The backend's own validity check, before anything is unpacked:
        // every identity is recomputed from the inputs it claims.
        let mut entry_ids = BTreeSet::new();
        for entry in &verified.index.entries {
            let manifest = &entry.manifest;
            if manifest.backend != self.name()
                || self.entry_identity(manifest)? != manifest.identity
            {
                return Err(bundle_invalid(format!(
                    "the entry {} does not have the identity of its inputs",
                    manifest.identity
                )));
            }
            if self.mode == CacheMode::Composable && manifest.members.len() != 1 {
                return Err(bundle_invalid(format!(
                    "the entry {} covers more than one repository",
                    manifest.identity
                )));
            }
            entry_ids.insert(manifest.identity.clone());
        }
        for artifact in &verified.index.artifacts {
            if artifact.entries.is_empty()
                || artifact.entries.iter().any(|entry| !entry_ids.contains(entry))
                || self.artifact_identity(&artifact.entries)? != artifact.identity
            {
                return Err(bundle_invalid(format!(
                    "the artifact {} does not have the identity of its entries",
                    artifact.identity
                )));
            }
        }
        Ok(())
    }
}

impl CacheBackend for StoreBackend {
    fn describe(&self) -> Result<BackendDescription, ProtocolError> {
        Ok(BackendDescription {
            name: self.name().to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_versions: vec![PROTOCOL_VERSION],
            schema_version: SCHEMA_VERSION,
            mode: self.mode,
        })
    }

    fn produce(&self, params: ProduceParams) -> Result<Artifact, ProtocolError> {
        match self.mode {
            CacheMode::WholeWorkspace => self.produce_whole(params),
            CacheMode::Composable => self.produce_composable(params),
        }
    }

    fn combine(&self, params: CombineParams) -> Result<Artifact, ProtocolError> {
        if self.mode == CacheMode::WholeWorkspace {
            return Err(ProtocolError::new(
                ErrorCode::NotComposable,
                "a whole-workspace backend has no combine: produce over the exact selection",
            ));
        }
        if params.artifacts.is_empty() {
            return Err(invalid("combine needs at least one artifact"));
        }
        let mut entries = Vec::new();
        let mut manifests = Vec::new();
        for identity in &params.artifacts {
            let artifact = self.store.artifact(identity)?;
            for entry in &artifact.entries {
                manifests.push(self.store.entry(entry)?);
                entries.push(entry.clone());
            }
        }
        let conflicts = self.conflicts(&manifests);
        if !conflicts.is_empty() {
            return Err(ProtocolError::incompatible(conflicts));
        }
        self.publish_artifact(entries)
    }

    fn compatible(&self, params: CompatibleParams) -> Result<Compatibility, ProtocolError> {
        let left = self.store.artifact(&params.left)?;
        let right = self.store.artifact(&params.right)?;
        let explanation = match self.mode {
            CacheMode::Composable => {
                let mut manifests = self.entries_of(&left)?;
                manifests.extend(self.entries_of(&right)?);
                self.conflicts(&manifests)
            }
            CacheMode::WholeWorkspace if left.identity == right.identity => Vec::new(),
            CacheMode::WholeWorkspace => {
                let (l, r) = (self.entries_of(&left)?, self.entries_of(&right)?);
                let mut explanation = match (l.as_slice(), r.as_slice()) {
                    ([l], [r]) => {
                        let mut differences = Self::differences(l, r);
                        differences.extend(self.builder_explanation(l, r));
                        differences
                    }
                    _ => Vec::new(),
                };
                if explanation.is_empty() {
                    explanation.push(Difference {
                        input: "identity".to_string(),
                        repository: None,
                        left: left.identity.clone().into(),
                        right: right.identity.clone().into(),
                    });
                }
                explanation
            }
        };
        Ok(Compatibility {
            compatible: explanation.is_empty(),
            explanation,
        })
    }

    fn contract(&self, params: ContractParams) -> Result<ContractOutcome, ProtocolError> {
        let artifact = self.store.artifact(&params.artifact)?;
        let wire = self.wire_artifact(&artifact)?;
        if let Some(unknown) = params.excluded.iter().find(|id| !wire.members.contains_key(*id)) {
            return Err(ProtocolError::new(
                ErrorCode::UnknownRepository,
                format!("{} does not cover {unknown}", params.artifact),
            ));
        }
        if let Some(paths) = &params.paths {
            check_contract_paths(&params, paths, &wire)?;
        }
        if self.mode == CacheMode::WholeWorkspace {
            return Ok(ContractOutcome::Rebuild {
                reason: "a whole-workspace backend cannot remove repositories from an artifact; \
                         produce over the remaining selection"
                    .to_string(),
            });
        }
        if (params.excluded.is_empty() && params.paths.is_none())
            || (self.has(Fault::ContractKeepsExcluded) && params.paths.is_none())
        {
            return Ok(ContractOutcome::Contracted { artifact: wire });
        }
        let excluded: BTreeSet<&String> = params.excluded.iter().collect();
        let mut remaining = Vec::new();
        for identity in &artifact.entries {
            let entry = self.store.entry(identity)?;
            if entry.members.keys().any(|id| excluded.contains(id)) {
                continue;
            }
            match &params.paths {
                Some(paths) if entry.members.contains_key(&paths.repository) => {
                    remaining.push(self.contract_entry_to_paths(&entry, &paths.keep)?);
                }
                _ => remaining.push(identity.clone()),
            }
        }
        if remaining.is_empty() {
            return Err(invalid(
                "contracting away every repository leaves nothing; produce over a selection instead",
            ));
        }
        Ok(ContractOutcome::Contracted {
            artifact: self.publish_artifact(remaining)?,
        })
    }

    fn export(&self, params: ExportParams) -> Result<ExportResult, ProtocolError> {
        if params.delivery.is_some() && !self.has(Fault::DeliveryAnswersPlainBundle) {
            // The shipped backends' bundles are imported by a backend; they
            // carry no checkouts, no software and no restore entry, so a
            // target without images cannot use one
            // (`specs/Named-Starting-Points.md` § "Transport without images").
            return Err(ProtocolError::new(
                ErrorCode::DeliveryUnsupported,
                format!(
                    "the {} backend cannot write a delivery bundle for a target without images",
                    self.name()
                ),
            ));
        }
        let destination = PathBuf::from(&params.destination);
        if !destination.is_absolute() {
            return Err(invalid(format!(
                "the destination {} is not absolute",
                params.destination
            )));
        }
        let mut identities: Vec<String> = Vec::new();
        for identity in &params.artifacts {
            if !identities.contains(identity) {
                identities.push(identity.clone());
            }
        }
        if self.has(Fault::ExportIncludesUnrequested) {
            for identity in self.store.artifact_identities()? {
                if !identities.contains(&identity) {
                    identities.push(identity);
                }
            }
        }
        let manifests = identities
            .iter()
            .map(|identity| self.store.artifact(identity))
            .collect::<Result<Vec<_>, _>>()?;
        let writer = bundle::Writer {
            name: self.name(),
            version: env!("CARGO_PKG_VERSION"),
            mode: self.mode,
        };
        let digest = bundle::write_bundle(&self.store, &writer, manifests, &destination)?;
        Ok(ExportResult {
            bundle: params.destination,
            digest,
            artifacts: identities,
        })
    }

    fn import(&self, params: ImportParams) -> Result<ImportResult, ProtocolError> {
        let verified = bundle::read_bundle(Path::new(&params.bundle), &params.digest)?;
        self.check_bundle(&verified)?;
        let bundle_invalid =
            |message: String| ProtocolError::new(ErrorCode::BundleInvalid, message);
        let staging = self.store.scratch()?;
        let dirs = verified.unpack(staging.path())?;
        for (entry, dir) in verified.index.entries.iter().zip(dirs) {
            let digest = crate::digest::tree_digest(&dir)
                .map_err(|error| internal(format!("{}: {error}", dir.display())))?;
            if digest != entry.manifest.content_digest {
                return Err(bundle_invalid(format!(
                    "the contents of {} do not match its content digest",
                    entry.manifest.identity
                )));
            }
            self.store.put_entry(entry.manifest.clone(), &dir)?;
        }
        let mut artifacts = Vec::new();
        for manifest in &verified.index.artifacts {
            self.put_manifest(manifest)?;
            artifacts.push(self.wire_artifact(manifest)?);
        }
        artifacts.sort_by(|a, b| a.identity.cmp(&b.identity));
        Ok(ImportResult { artifacts })
    }

    fn inspect(&self, params: InspectParams) -> Result<BundleManifest, ProtocolError> {
        let digest = if self.has(Fault::InspectSkipsDigest) {
            // The bundle's own digest, whatever the caller was given.
            crate::digest::file_address(Path::new(&params.bundle))
                .map_err(|error| internal(format!("{}: {error}", params.bundle)))?
        } else {
            params.digest.clone()
        };
        let verified = bundle::read_bundle(Path::new(&params.bundle), &digest)?;
        self.check_bundle(&verified)?;
        let index = &verified.index;
        let (Some(version), Some(mode)) = (&index.backend_version, index.backend_mode) else {
            return Err(ProtocolError::new(
                ErrorCode::BundleInvalid,
                "the bundle records no backend version or mode (written before cache backend schema revision 3)",
            ));
        };
        let tenants: BTreeSet<&str> =
            index.entries.iter().map(|entry| entry.manifest.tenant.as_str()).collect();
        let tenant = match tenants.into_iter().collect::<Vec<_>>().as_slice() {
            [one] => one.to_string(),
            other => {
                return Err(ProtocolError::new(
                    ErrorCode::BundleInvalid,
                    format!(
                        "the bundle's entries are of {} tenants, not one",
                        other.len()
                    ),
                ));
            }
        };
        let mut artifacts: Vec<String> =
            index.artifacts.iter().map(|artifact| artifact.identity.clone()).collect();
        artifacts.sort();
        Ok(BundleManifest {
            backend: BundleBackend {
                name: index.backend.clone(),
                version: version.clone(),
                mode,
            },
            tenant,
            artifacts,
            repositories: Vec::new(),
            software: false,
            roots: Vec::new(),
            restore: None,
            activate: None,
        })
    }
}

/// Check `contract`'s `paths` (schema revision 2): a member of the artifact
/// that is not excluded, and sorted, unique, safe directories.
fn check_contract_paths(
    params: &ContractParams,
    paths: &ContractPaths,
    artifact: &Artifact,
) -> Result<(), ProtocolError> {
    if !artifact.members.contains_key(&paths.repository) {
        return Err(ProtocolError::new(
            ErrorCode::UnknownRepository,
            format!(
                "{} does not cover {}, whose paths were asked for",
                params.artifact, paths.repository
            ),
        ));
    }
    if params.excluded.contains(&paths.repository) {
        return Err(invalid(format!(
            "{} is both excluded and cut to paths",
            paths.repository
        )));
    }
    let sorted_unique = paths.keep.windows(2).all(|pair| pair[0] < pair[1]);
    if paths.keep.is_empty()
        || !sorted_unique
        || paths.keep.iter().any(|dir| !safe_relative_path(dir) || dir.ends_with('/'))
    {
        return Err(invalid(format!(
            "the paths {:?} of {} are not sorted, unique, safe relative directories",
            paths.keep, paths.repository
        )));
    }
    Ok(())
}

/// Copy of `from` restricted to Git's cone over `keep`
/// (<https://git-scm.com/docs/git-sparse-checkout#_internalscone_pattern_set>):
/// every directory of `keep` in full, and the files (not the directories)
/// directly in the root and in each directory leading to a kept one.
fn copy_cone(from: &Path, to: &Path, keep: &[String]) -> std::io::Result<()> {
    let kept: BTreeSet<PathBuf> = keep.iter().map(PathBuf::from).collect();
    let mut leading: BTreeSet<PathBuf> = BTreeSet::from([PathBuf::new()]);
    for dir in &kept {
        let mut ancestor = dir.clone();
        while ancestor.pop() {
            leading.insert(ancestor.clone());
        }
    }
    std::fs::create_dir_all(to)?;
    for level in &leading {
        let source = from.join(level);
        let entries = match std::fs::read_dir(&source) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let relative = level.join(entry.file_name());
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                if kept.contains(&relative) {
                    crate::digest::copy_tree(&entry.path(), &to.join(&relative), &[])?;
                } else if leading.contains(&relative) {
                    std::fs::create_dir_all(to.join(&relative))?;
                }
            } else if file_type.is_symlink() {
                copy_symlink(&entry.path(), &to.join(&relative))?;
            } else {
                std::fs::copy(entry.path(), to.join(&relative))?;
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(from)?, to)
}

#[cfg(not(unix))]
fn copy_symlink(from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(format!(
        "{} is a symbolic link, which this platform's store does not copy",
        from.display()
    )))
}
