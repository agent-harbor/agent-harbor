// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The conformance suite: the laws every cache backend is held to
//! (`specs/Named-Starting-Points.md` § "Cache algebra" → "Laws" and
//! "Conformance suite").
//!
//! [`run`] opens backends through a [`BackendFactory`] (an in-process
//! backend or a backend process, each over a store directory the suite owns)
//! and talks to them only through the wire form ([`WireBackend`]), so the
//! envelope rules are checked for every backend and a process backend is
//! checked exactly as Agent Harbor will use it. Each law is a named check,
//! reported on its own; a backend passes when every check of its declared
//! mode passes.
//!
//! Content properties are checked by content. Every repository of the
//! [`ConformanceFixture`] holds a unique marker string its build outputs
//! carry; an artifact's bundle is imported into a fresh backend over an empty
//! store and every byte of that store is scanned. The markers of repositories
//! the artifact must not hold must be absent, and the markers of those it
//! must hold must be present (the vacuity guard: a scan that cannot see a
//! marker proves nothing).

use crate::CacheBackend;
use crate::client::{InProcessTransport, ProcessTransport, Transport, WireBackend};
use crate::digest::{bytes_address, contains, scan_tree};
use crate::protocol::{
    Artifact, BackendDescription, CacheMode, CombineParams, CompatibleParams, ContractOutcome,
    ContractParams, Difference, ErrorCode, ExportParams, ExportResult, ImportParams, Member,
    PROTOCOL_VERSION, ProduceParams, ProtocolError,
};
use crate::records::{ArtifactRecord, RecordError, RecordStore};
use crate::schema::{self, Definition};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The checks.
pub mod checks {
    use crate::protocol::CacheMode;

    /// `describe` answers per the schema, speaks protocol version 1 and a
    /// known schema revision, and declares a mode.
    pub const DESCRIBE: &str = "describe-conforms";
    /// A request in another protocol version (older or newer) is refused with
    /// `unsupported-protocol-version` naming the version.
    pub const VERSION_REFUSAL: &str = "unknown-protocol-version-refused";
    /// An operation version 1 does not define is refused with
    /// `unknown-operation` naming it and the version.
    pub const UNKNOWN_OPERATION: &str = "unknown-operation-refused";
    /// The same inputs give the same identity and content digest.
    pub const PRODUCE_DETERMINISTIC: &str = "produce-is-deterministic";
    /// A changed revision, configuration, toolchain or tenant changes the
    /// identity.
    pub const IDENTITY_SEMANTIC: &str = "identity-covers-semantic-inputs";
    /// A relocated workspace root does not change the identity.
    pub const IDENTITY_INCIDENTAL: &str = "identity-ignores-incidental-paths";
    /// One identity, one content digest and set of parents, across every
    /// artifact the suite observed.
    pub const IDENTITY_NOT_REUSED: &str = "identity-not-reused";
    /// `compatible` is reflexive and symmetric, and explains a configuration
    /// difference by naming the key.
    pub const COMPATIBLE_EXPLAINS: &str = "compatible-explains-differences";
    /// A bundle holds exactly the requested artifacts.
    pub const EXPORT_EXACT: &str = "export-holds-exactly-the-requested";
    /// `import` refuses a bundle failing its digest and unpacks nothing.
    pub const IMPORT_VERIFIES: &str = "import-verifies-the-bundle";
    /// `combine` does not depend on order or grouping (composable).
    pub const COMBINE_ORDER_INDEPENDENT: &str = "combine-is-order-independent";
    /// `produce` over a selection equals combining the per-repository
    /// productions, and the parents the combination reports are artifacts of
    /// the backend (composable).
    pub const PRODUCE_EQUALS_COMBINED: &str = "produce-equals-combined-productions";
    /// Contracting a combined artifact equals producing over the remaining
    /// selection, and nothing of the excluded repository remains
    /// (composable).
    pub const CONTRACT_EQUALS_PRODUCE: &str = "contract-equals-produce-over-remaining";
    /// `combine` of incompatible artifacts is refused with the explanation
    /// (composable).
    pub const COMBINE_REFUSES_INCOMPATIBLE: &str = "combine-refuses-incompatible";
    /// `combine` is refused with `not-composable` (whole-workspace).
    pub const COMBINE_REFUSED_WHOLE: &str = "combine-refused-whole-workspace";
    /// `contract` answers rebuild (whole-workspace).
    pub const CONTRACT_REBUILDS: &str = "contract-answers-rebuild";

    /// The checks of every mode.
    pub const COMMON: [&str; 10] = [
        DESCRIBE,
        VERSION_REFUSAL,
        UNKNOWN_OPERATION,
        PRODUCE_DETERMINISTIC,
        IDENTITY_SEMANTIC,
        IDENTITY_INCIDENTAL,
        IDENTITY_NOT_REUSED,
        COMPATIBLE_EXPLAINS,
        EXPORT_EXACT,
        IMPORT_VERIFIES,
    ];
    /// The checks of a composable backend only.
    pub const COMPOSABLE: [&str; 4] = [
        COMBINE_ORDER_INDEPENDENT,
        PRODUCE_EQUALS_COMBINED,
        CONTRACT_EQUALS_PRODUCE,
        COMBINE_REFUSES_INCOMPATIBLE,
    ];
    /// The checks of a whole-workspace backend only.
    pub const WHOLE_WORKSPACE: [&str; 2] = [COMBINE_REFUSED_WHOLE, CONTRACT_REBUILDS];

    /// Every check a backend of `mode` must pass, in the order they run.
    pub fn for_mode(mode: CacheMode) -> Vec<&'static str> {
        let mut all = COMMON.to_vec();
        match mode {
            CacheMode::Composable => all.extend(COMPOSABLE),
            CacheMode::WholeWorkspace => all.extend(WHOLE_WORKSPACE),
        }
        all
    }
}

/// One repository of the fixture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureRepository {
    /// Its path relative to the workspace root.
    pub path: String,
    /// The revision checked out there.
    pub revision: String,
    /// Another revision, for the identity checks.
    pub alternate_revision: String,
    /// A string unique to this repository that its build outputs carry.
    pub marker: String,
}

/// What the suite runs against. The repositories must be independent of each
/// other (no repository's outputs depend on another's), so that a composable
/// backend can always contract them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConformanceFixture {
    /// The materialized layout.
    pub workspace_root: PathBuf,
    /// A copy of the same layout at another path.
    pub relocated_root: PathBuf,
    /// At least three repositories, by id.
    pub repositories: BTreeMap<String, FixtureRepository>,
    /// A configuration.
    pub configuration: Map<String, Value>,
    /// Another, differing from the first in at least one key.
    pub alternate_configuration: Map<String, Value>,
    /// A toolchain.
    pub toolchain: BTreeMap<String, String>,
    /// Another.
    pub alternate_toolchain: BTreeMap<String, String>,
    /// A tenant.
    pub tenant: String,
    /// Another.
    pub alternate_tenant: String,
}

impl ConformanceFixture {
    /// A fixture of three plain directories (`alpha`, `beta`, `gamma`), each
    /// holding a source file with its marker, under `dir/workspace`, and a
    /// copy under `dir/relocated`. Any backend whose build carries its
    /// sources' bytes into its outputs (the reference backends' synthetic
    /// builder) can run over it.
    pub fn synthetic(dir: &Path) -> std::io::Result<Self> {
        let nonce = format!(
            "{:x}{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let workspace_root = dir.join("workspace");
        let relocated_root = dir.join("relocated");
        let mut repositories = BTreeMap::new();
        for (index, id) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
            let marker = format!("AH-NSP2-MARKER-{id}-{nonce}");
            for root in [&workspace_root, &relocated_root] {
                let repo = root.join(id);
                std::fs::create_dir_all(repo.join("src"))?;
                std::fs::write(
                    repo.join("src/lib.txt"),
                    format!("{id} sources\n{marker}\n"),
                )?;
                std::fs::write(repo.join("README"), format!("the {id} repository\n"))?;
            }
            repositories.insert(
                id.to_string(),
                FixtureRepository {
                    path: id.to_string(),
                    revision: format!("{:040x}", index + 1),
                    alternate_revision: format!("{:040x}", index + 101),
                    marker,
                },
            );
        }
        let configuration: Map<String, Value> =
            serde_json::from_value(serde_json::json!({ "profile": "debug", "features": ["base"] }))
                .unwrap_or_default();
        let alternate_configuration: Map<String, Value> = serde_json::from_value(
            serde_json::json!({ "profile": "debug", "features": ["base", "extra"] }),
        )
        .unwrap_or_default();
        Ok(Self {
            workspace_root,
            relocated_root,
            repositories,
            configuration,
            alternate_configuration,
            toolchain: BTreeMap::from([("rustc".to_string(), "1.94.1".to_string())]),
            alternate_toolchain: BTreeMap::from([("rustc".to_string(), "1.95.0".to_string())]),
            tenant: "org-conformance-a".to_string(),
            alternate_tenant: "org-conformance-b".to_string(),
        })
    }
}

/// Opens backends over store directories the suite owns.
pub trait BackendFactory {
    /// A transport to a backend whose state lives under `store` (an empty
    /// directory).
    fn open(&self, store: &Path) -> Result<Box<dyn Transport>, String>;
}

impl Transport for Box<dyn Transport> {
    fn exchange(&self, request: &Value) -> Result<Value, String> {
        (**self).exchange(request)
    }
}

/// In-process backends made by a function of the store directory.
pub struct InProcessFactory<F>(pub F);

impl<F, B> BackendFactory for InProcessFactory<F>
where
    F: Fn(&Path) -> Result<B, ProtocolError>,
    B: CacheBackend + 'static,
{
    fn open(&self, store: &Path) -> Result<Box<dyn Transport>, String> {
        let backend = (self.0)(store).map_err(|error| error.to_string())?;
        Ok(Box::new(InProcessTransport::new(backend)))
    }
}

/// Backend processes: `argv` with every `{store}` replaced by the store
/// directory.
#[derive(Clone, Debug)]
pub struct ProcessFactory {
    /// The command line template.
    pub argv: Vec<String>,
}

impl BackendFactory for ProcessFactory {
    fn open(&self, store: &Path) -> Result<Box<dyn Transport>, String> {
        let store = store.display().to_string();
        let argv = self.argv.iter().map(|arg| arg.replace("{store}", &store)).collect();
        Ok(Box::new(ProcessTransport::new(argv)?))
    }
}

/// One check's outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", content = "reason", rename_all = "kebab-case")]
pub enum CheckOutcome {
    /// It passed.
    Passed,
    /// It failed, with the reason.
    Failed(String),
    /// It could not run, because something it depends on failed.
    NotRun(String),
}

/// One check of the report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckResult {
    /// The check's name (see [`checks`]).
    pub name: &'static str,
    /// Its outcome.
    pub outcome: CheckOutcome,
}

/// The suite's report.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ConformanceReport {
    /// The backend's description, when `describe` answered.
    pub backend: Option<BackendDescription>,
    /// Every check, in order.
    pub checks: Vec<CheckResult>,
}

impl ConformanceReport {
    /// Whether every check of the backend's mode ran and passed.
    pub fn passed(&self) -> bool {
        let Some(backend) = &self.backend else {
            return false;
        };
        let expected = checks::for_mode(backend.mode);
        expected.len() == self.checks.len()
            && expected.iter().all(|name| self.outcome(name) == Some(&CheckOutcome::Passed))
    }

    /// The names of the checks that did not pass.
    pub fn not_passed(&self) -> Vec<&'static str> {
        self.checks
            .iter()
            .filter(|check| check.outcome != CheckOutcome::Passed)
            .map(|check| check.name)
            .collect()
    }

    /// The outcome of check `name`.
    pub fn outcome(&self, name: &str) -> Option<&CheckOutcome> {
        self.checks.iter().find(|check| check.name == name).map(|check| &check.outcome)
    }

    fn record(&mut self, name: &'static str, outcome: Result<(), String>) {
        self.checks.push(CheckResult {
            name,
            outcome: match outcome {
                Ok(()) => CheckOutcome::Passed,
                Err(reason) => CheckOutcome::Failed(reason),
            },
        });
    }
}

type Backend = WireBackend<Box<dyn Transport>>;

/// What one `produce` call is made of.
#[derive(Clone)]
struct Inputs<'a> {
    repositories: Vec<&'a str>,
    root: &'a Path,
    alternate_revision_of: Option<&'a str>,
    configuration: &'a Map<String, Value>,
    toolchain: &'a BTreeMap<String, String>,
    tenant: &'a str,
}

struct Suite<'a> {
    factory: &'a dyn BackendFactory,
    fixture: &'a ConformanceFixture,
    work_dir: PathBuf,
    primary: Backend,
    records: RecordStore,
    description: BackendDescription,
    reuse: RefCell<Vec<String>>,
    counter: RefCell<u32>,
    ids: Vec<&'a str>,
}

fn describe_error(context: &str, error: &ProtocolError) -> String {
    format!("{context}: {error}")
}

impl<'a> Suite<'a> {
    fn base(&self, repositories: &[&'a str]) -> Inputs<'a> {
        Inputs {
            repositories: repositories.to_vec(),
            root: &self.fixture.workspace_root,
            alternate_revision_of: None,
            configuration: &self.fixture.configuration,
            toolchain: &self.fixture.toolchain,
            tenant: &self.fixture.tenant,
        }
    }

    fn params(&self, inputs: &Inputs<'_>) -> ProduceParams {
        let members = inputs
            .repositories
            .iter()
            .map(|id| {
                let repository = &self.fixture.repositories[*id];
                let revision = if inputs.alternate_revision_of == Some(*id) {
                    repository.alternate_revision.clone()
                } else {
                    repository.revision.clone()
                };
                (
                    id.to_string(),
                    Member {
                        revision,
                        path: repository.path.clone(),
                    },
                )
            })
            .collect();
        ProduceParams {
            tenant: inputs.tenant.to_string(),
            members,
            configuration: inputs.configuration.clone(),
            toolchain: inputs.toolchain.clone(),
            workspace_root: inputs.root.display().to_string(),
        }
    }

    /// Record `artifact` (and its parts) for the identity-not-reused check.
    fn observe(&self, artifact: &Artifact) {
        let record = ArtifactRecord::new("conformance", &self.description, artifact);
        if let Err(error) = self.records.register(&record) {
            self.reuse.borrow_mut().push(match error {
                RecordError::Conflict { identity, fields } => {
                    format!("{identity} came back with another {}", fields.join(", "))
                }
                other => other.to_string(),
            });
        }
    }

    fn produce_on(&self, backend: &Backend, inputs: &Inputs<'_>) -> Result<Artifact, String> {
        let artifact = backend.produce(self.params(inputs)).map_err(|error| {
            describe_error(&format!("produce {:?}", inputs.repositories), &error)
        })?;
        self.observe(&artifact);
        Ok(artifact)
    }

    fn produce(&self, inputs: &Inputs<'_>) -> Result<Artifact, String> {
        self.produce_on(&self.primary, inputs)
    }

    fn combine(&self, artifacts: &[&Artifact]) -> Result<Artifact, String> {
        let identities: Vec<String> = artifacts.iter().map(|a| a.identity.clone()).collect();
        let artifact = self
            .primary
            .combine(CombineParams {
                artifacts: identities.clone(),
            })
            .map_err(|error| describe_error(&format!("combine {identities:?}"), &error))?;
        self.observe(&artifact);
        Ok(artifact)
    }

    /// Combine in the canonical order (by identity): order independence is
    /// checked by its own law, and every other law must hold without it.
    fn combine_sorted(&self, artifacts: &[&Artifact]) -> Result<Artifact, String> {
        let mut sorted = artifacts.to_vec();
        sorted.sort_by(|a, b| a.identity.cmp(&b.identity));
        self.combine(&sorted)
    }

    /// A fresh backend over an empty store, and that store's directory.
    fn fresh(&self) -> Result<(Backend, PathBuf), String> {
        let n = {
            let mut counter = self.counter.borrow_mut();
            *counter += 1;
            *counter
        };
        let store = self.work_dir.join("stores").join(format!("fresh-{n}"));
        std::fs::create_dir_all(&store).map_err(|error| format!("{}: {error}", store.display()))?;
        Ok((WireBackend::new(self.factory.open(&store)?), store))
    }

    fn bundle_path(&self) -> Result<PathBuf, String> {
        let n = {
            let mut counter = self.counter.borrow_mut();
            *counter += 1;
            *counter
        };
        let dir = self.work_dir.join("bundles");
        std::fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        Ok(dir.join(format!("bundle-{n}.bin")))
    }

    fn export(&self, artifacts: &[&Artifact]) -> Result<ExportResult, String> {
        let destination = self.bundle_path()?;
        let identities: Vec<String> = artifacts.iter().map(|a| a.identity.clone()).collect();
        let result = self
            .primary
            .export(ExportParams {
                artifacts: identities.clone(),
                destination: destination.display().to_string(),
                delivery: None,
            })
            .map_err(|error| describe_error(&format!("export {identities:?}"), &error))?;
        let bytes = std::fs::read(&destination)
            .map_err(|error| format!("the bundle {}: {error}", destination.display()))?;
        if bytes_address(&bytes) != result.digest {
            return Err(format!(
                "export reported digest {} but the bundle's bytes are {}",
                result.digest,
                bytes_address(&bytes)
            ));
        }
        Ok(result)
    }

    /// The markers of `ids` found anywhere under `root`.
    fn markers_in_tree(&self, root: &Path, ids: &[&str]) -> Result<BTreeSet<String>, String> {
        let mut found = BTreeSet::new();
        scan_tree(root, &mut |_, bytes| {
            for id in ids {
                if contains(bytes, self.fixture.repositories[*id].marker.as_bytes()) {
                    found.insert(id.to_string());
                }
            }
        })
        .map_err(|error| format!("scanning {}: {error}", root.display()))?;
        Ok(found)
    }

    fn markers_in_file(&self, path: &Path, ids: &[&str]) -> Result<BTreeSet<String>, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(ids
            .iter()
            .filter(|id| contains(&bytes, self.fixture.repositories[**id].marker.as_bytes()))
            .map(|id| id.to_string())
            .collect())
    }

    /// Export `artifact` alone, import it into a fresh backend, and require
    /// exactly the repositories `present` to be in what arrived: their
    /// markers present, every other repository's absent, in the imported
    /// store and in the bundle file.
    fn transported_content(&self, artifact: &Artifact, present: &[&str]) -> Result<(), String> {
        let exported = self.export(&[artifact])?;
        if exported.artifacts != vec![artifact.identity.clone()] {
            return Err(format!(
                "export of [{}] reported {:?}",
                artifact.identity, exported.artifacts
            ));
        }
        let (target, target_store) = self.fresh()?;
        let imported = target
            .import(ImportParams {
                bundle: exported.bundle.clone(),
                digest: exported.digest.clone(),
            })
            .map_err(|error| describe_error("import", &error))?;
        let identities: Vec<&String> = imported.artifacts.iter().map(|a| &a.identity).collect();
        if identities != vec![&artifact.identity] {
            return Err(format!(
                "importing the bundle of [{}] made {identities:?} available",
                artifact.identity
            ));
        }
        for imported in &imported.artifacts {
            self.observe(imported);
            // The parents a combined artifact reports are artifacts of the
            // backend that imported it.
            for parent in &imported.parents {
                target
                    .compatible(CompatibleParams {
                        left: parent.identity.clone(),
                        right: parent.identity.clone(),
                    })
                    .map_err(|error| {
                        describe_error(
                            &format!("the imported parent {} is not an artifact", parent.identity),
                            &error,
                        )
                    })?;
            }
        }
        let absent: Vec<&str> =
            self.ids.iter().copied().filter(|id| !present.contains(id)).collect();
        let in_store = self.markers_in_tree(&target_store, &self.ids)?;
        let in_bundle = self.markers_in_file(Path::new(&exported.bundle), &absent)?;
        let missing: Vec<&&str> = present.iter().filter(|id| !in_store.contains(**id)).collect();
        if !missing.is_empty() {
            return Err(format!(
                "vacuous: the markers of {missing:?} are not in the imported store, so the scan cannot see content"
            ));
        }
        let leaked: Vec<&&str> = absent
            .iter()
            .filter(|id| in_store.contains(**id) || in_bundle.contains(**id))
            .collect();
        if !leaked.is_empty() {
            return Err(format!(
                "content of {leaked:?} arrived with an artifact over {present:?}"
            ));
        }
        Ok(())
    }

    // ---- the checks --------------------------------------------------------

    fn version_refusal(&self) -> Result<(), String> {
        for version in [0u32, PROTOCOL_VERSION + 1] {
            let request = serde_json::json!({
                "protocol_version": version,
                "operation": "describe",
                "params": {}
            });
            let response = self.primary.exchange_raw(&request)?;
            schema::validate(Definition::ErrorResponse, &response).map_err(|errors| {
                format!("the refusal of version {version} violates the schema: {errors:?}")
            })?;
            let error = &response["error"];
            if error["code"] != "unsupported-protocol-version" {
                return Err(format!("version {version} was answered with {response}"));
            }
            if error["supported_versions"] != serde_json::json!([PROTOCOL_VERSION]) {
                return Err(format!(
                    "the refusal of version {version} does not list the versions spoken: {response}"
                ));
            }
            let message = error["message"].as_str().unwrap_or_default();
            if !message.contains(&version.to_string()) {
                return Err(format!(
                    "the refusal of version {version} does not name it: {message:?}"
                ));
            }
        }
        Ok(())
    }

    fn unknown_operation(&self) -> Result<(), String> {
        let request = serde_json::json!({
            "protocol_version": PROTOCOL_VERSION,
            "operation": "merge",
            "params": {}
        });
        let response = self.primary.exchange_raw(&request)?;
        schema::validate(Definition::ErrorResponse, &response)
            .map_err(|errors| format!("the refusal violates the schema: {errors:?}"))?;
        if response["error"]["code"] != "unknown-operation" {
            return Err(format!("an unknown operation was answered with {response}"));
        }
        let message = response["error"]["message"].as_str().unwrap_or_default();
        if !message.contains("merge") || !message.contains(&PROTOCOL_VERSION.to_string()) {
            return Err(format!(
                "the refusal does not name the operation and the version: {message:?}"
            ));
        }
        Ok(())
    }

    fn produce_deterministic(&self) -> Result<(), String> {
        for selection in [vec![self.ids[0]], vec![self.ids[0], self.ids[1]]] {
            let first = self.produce(&self.base(&selection))?;
            let second = self.produce(&self.base(&selection))?;
            if first.identity != second.identity || first.content_digest != second.content_digest {
                return Err(format!(
                    "producing {selection:?} twice gave {} ({}) and {} ({})",
                    first.identity, first.content_digest, second.identity, second.content_digest
                ));
            }
            let expected: BTreeSet<&str> = selection.iter().copied().collect();
            let members: BTreeSet<&str> = first.members.keys().map(String::as_str).collect();
            if members != expected {
                return Err(format!("producing {selection:?} covered {members:?}"));
            }
        }
        Ok(())
    }

    fn identity_semantic(&self) -> Result<(), String> {
        let selection = [self.ids[0], self.ids[1]];
        let base = self.produce(&self.base(&selection))?;
        let fixture = self.fixture;
        let variants: [(&str, Inputs<'_>); 4] = [
            (
                "a revision",
                Inputs {
                    alternate_revision_of: Some(self.ids[0]),
                    ..self.base(&selection)
                },
            ),
            (
                "the configuration",
                Inputs {
                    configuration: &fixture.alternate_configuration,
                    ..self.base(&selection)
                },
            ),
            (
                "the toolchain",
                Inputs {
                    toolchain: &fixture.alternate_toolchain,
                    ..self.base(&selection)
                },
            ),
            (
                "the tenant",
                Inputs {
                    tenant: &fixture.alternate_tenant,
                    ..self.base(&selection)
                },
            ),
        ];
        let mut unchanged = Vec::new();
        for (input, inputs) in &variants {
            let varied = self.produce(inputs)?;
            if varied.identity == base.identity {
                unchanged.push(*input);
            }
        }
        if unchanged.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "changing {} did not change the identity",
                unchanged.join(", ")
            ))
        }
    }

    fn identity_incidental(&self) -> Result<(), String> {
        let selection = [self.ids[0], self.ids[1]];
        let base = self.produce(&self.base(&selection))?;
        let relocated = self.produce(&Inputs {
            root: &self.fixture.relocated_root,
            ..self.base(&selection)
        })?;
        if base.identity != relocated.identity {
            return Err(format!(
                "relocating the workspace root changed the identity from {} to {}",
                base.identity, relocated.identity
            ));
        }
        Ok(())
    }

    fn configuration_keys(&self) -> Vec<String> {
        let (a, b) = (
            &self.fixture.configuration,
            &self.fixture.alternate_configuration,
        );
        let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
        keys.into_iter().filter(|key| a.get(*key) != b.get(*key)).cloned().collect()
    }

    fn compatible_explains(&self) -> Result<(), String> {
        let keys = self.configuration_keys();
        if keys.is_empty() {
            return Err("the fixture's two configurations do not differ".to_string());
        }
        let one = self.produce(&self.base(&[self.ids[0]]))?;
        let other = self.produce(&Inputs {
            configuration: &self.fixture.alternate_configuration,
            ..self.base(&[self.ids[0]])
        })?;
        let ask = |left: &Artifact, right: &Artifact| {
            self.primary
                .compatible(CompatibleParams {
                    left: left.identity.clone(),
                    right: right.identity.clone(),
                })
                .map_err(|error| describe_error("compatible", &error))
        };
        let same = ask(&one, &one)?;
        if !same.compatible || !same.explanation.is_empty() {
            return Err(format!(
                "an artifact is not compatible with itself: {same:?}"
            ));
        }
        let forward = ask(&one, &other)?;
        let backward = ask(&other, &one)?;
        if forward.compatible || backward.compatible {
            return Err(format!(
                "builds of {} with configurations differing in {keys:?} are reported compatible",
                self.ids[0]
            ));
        }
        let inputs = |explanation: &[Difference]| -> BTreeSet<(String, Option<String>)> {
            explanation.iter().map(|d| (d.input.clone(), d.repository.clone())).collect()
        };
        if inputs(&forward.explanation) != inputs(&backward.explanation) {
            return Err(format!(
                "compatible is not symmetric: {:?} against {:?}",
                forward.explanation, backward.explanation
            ));
        }
        let named = keys.iter().any(|key| {
            forward.explanation.iter().any(|d| d.input == format!("configuration.{key}"))
        });
        if !named {
            return Err(format!(
                "the explanation {:?} does not name the configuration keys {keys:?}",
                forward.explanation
            ));
        }
        Ok(())
    }

    fn export_exact(&self) -> Result<(), String> {
        let wanted = self.produce(&self.base(&[self.ids[0]]))?;
        // Other artifacts the store holds, which must not travel with it.
        self.produce(&self.base(&[self.ids[1]]))?;
        self.produce(&self.base(&[self.ids[2]]))?;
        self.transported_content(&wanted, &[self.ids[0]])
    }

    fn import_verifies(&self) -> Result<(), String> {
        let artifact = self.produce(&self.base(&[self.ids[0]]))?;
        let exported = self.export(&[&artifact])?;
        let mut bytes = std::fs::read(&exported.bundle)
            .map_err(|error| format!("{}: {error}", exported.bundle))?;
        let tampered = self.bundle_path()?;
        let last = bytes.len().checked_sub(1).ok_or("the bundle is empty")?;
        bytes[last] ^= 0x01;
        std::fs::write(&tampered, &bytes)
            .map_err(|error| format!("{}: {error}", tampered.display()))?;
        let (target, target_store) = self.fresh()?;
        for (case, params) in [
            (
                "a tampered bundle",
                ImportParams {
                    bundle: tampered.display().to_string(),
                    digest: exported.digest.clone(),
                },
            ),
            (
                "the bundle under another digest",
                ImportParams {
                    bundle: exported.bundle.clone(),
                    digest: bytes_address(b"another bundle"),
                },
            ),
        ] {
            match target.import(params) {
                Err(error) if error.code == ErrorCode::BundleInvalid => {}
                other => return Err(format!("{case} was answered with {other:?}")),
            }
        }
        let leaked = self.markers_in_tree(&target_store, &self.ids)?;
        if !leaked.is_empty() {
            return Err(format!(
                "refused imports left content of {leaked:?} in the target store"
            ));
        }
        // Vacuity guard: the intact bundle imports, with the same artifact.
        let imported = target
            .import(ImportParams {
                bundle: exported.bundle.clone(),
                digest: exported.digest.clone(),
            })
            .map_err(|error| describe_error("importing the intact bundle", &error))?;
        // (Whether it holds only that artifact is export-holds-exactly-the-
        // requested's question.)
        if !imported.artifacts.iter().any(|only| {
            only.identity == artifact.identity && only.content_digest == artifact.content_digest
        }) {
            return Err(format!(
                "the intact bundle of {} imported as {:?}",
                artifact.identity, imported.artifacts
            ));
        }
        Ok(())
    }

    fn combine_order_independent(&self) -> Result<(), String> {
        let [a, b, c] =
            [self.ids[0], self.ids[1], self.ids[2]].map(|id| self.produce(&self.base(&[id])));
        let (a, b, c) = (a?, b?, c?);
        let reference = self.combine(&[&a, &b, &c])?;
        let ab = self.combine(&[&a, &b])?;
        let bc = self.combine(&[&b, &c])?;
        let ba = self.combine(&[&b, &a])?;
        if ab.identity != ba.identity {
            return Err(format!(
                "combine([a, b]) is {} but combine([b, a]) is {}",
                ab.identity, ba.identity
            ));
        }
        let cases = [
            ("combine([c, b, a])", self.combine(&[&c, &b, &a])?),
            ("combine([b, a, c])", self.combine(&[&b, &a, &c])?),
            ("combine([combine([a, b]), c])", self.combine(&[&ab, &c])?),
            ("combine([a, combine([b, c])])", self.combine(&[&a, &bc])?),
        ];
        for (case, combined) in cases {
            if combined.identity != reference.identity
                || combined.content_digest != reference.content_digest
            {
                return Err(format!(
                    "{case} is {} but combine([a, b, c]) is {}",
                    combined.identity, reference.identity
                ));
            }
        }
        Ok(())
    }

    fn produce_equals_combined(&self) -> Result<(), String> {
        let parts: Vec<Artifact> = self
            .ids
            .iter()
            .map(|id| self.produce(&self.base(&[*id])))
            .collect::<Result<_, _>>()?;
        let produced = self.produce(&self.base(&self.ids))?;
        let combined = self.combine_sorted(&parts.iter().collect::<Vec<_>>())?;
        if produced.identity != combined.identity
            || produced.content_digest != combined.content_digest
            || produced.parents != combined.parents
        {
            return Err(format!(
                "produce over {:?} is {} ({}) but combining the per-repository productions is {} ({})",
                self.ids,
                produced.identity,
                produced.content_digest,
                combined.identity,
                combined.content_digest
            ));
        }
        // The parents a combined artifact reports are artifacts of the
        // backend (after an import too: `transported_content`). Checked on a
        // fresh backend that produced only the whole selection, so the
        // parents cannot be artifacts merely because the per-repository
        // productions above made them so.
        let (fresh, _) = self.fresh()?;
        let whole = self.produce_on(&fresh, &self.base(&self.ids))?;
        if whole.parents.len() != self.ids.len() {
            return Err(format!(
                "producing over {} repositories reports {} parents",
                self.ids.len(),
                whole.parents.len()
            ));
        }
        for parent in &whole.parents {
            let answer = fresh
                .compatible(CompatibleParams {
                    left: parent.identity.clone(),
                    right: parent.identity.clone(),
                })
                .map_err(|error| {
                    describe_error(
                        &format!("the parent {} is not an artifact", parent.identity),
                        &error,
                    )
                })?;
            if !answer.compatible {
                return Err(format!(
                    "the parent {} is not compatible with itself: {answer:?}",
                    parent.identity
                ));
            }
        }
        Ok(())
    }

    /// `Ok(None)`: passed; `Ok(Some(reason))`: the identity part passed and
    /// the content part could not run.
    fn contract_equals_produce(
        &self,
        export_holds_exactly: bool,
    ) -> Result<Option<String>, String> {
        let parts: Vec<Artifact> = self
            .ids
            .iter()
            .map(|id| self.produce(&self.base(&[*id])))
            .collect::<Result<_, _>>()?;
        let combined = self.combine_sorted(&parts.iter().collect::<Vec<_>>())?;
        let excluded = *self.ids.last().ok_or("no repositories")?;
        let remaining: Vec<&str> = self.ids.iter().copied().filter(|id| *id != excluded).collect();
        let outcome = self
            .primary
            .contract(ContractParams {
                artifact: combined.identity.clone(),
                excluded: vec![excluded.to_string()],
                paths: None,
            })
            .map_err(|error| describe_error("contract", &error))?;
        let contracted = match outcome {
            ContractOutcome::Contracted { artifact } => artifact,
            ContractOutcome::Rebuild { reason } => {
                return Err(format!(
                    "contract answered rebuild for independent repositories: {reason}"
                ));
            }
        };
        self.observe(&contracted);
        if contracted.members.contains_key(excluded) {
            return Err(format!(
                "the contracted artifact {} still covers the excluded {excluded}",
                contracted.identity
            ));
        }
        let produced = self.produce(&self.base(&remaining))?;
        if contracted.identity != produced.identity
            || contracted.content_digest != produced.content_digest
        {
            return Err(format!(
                "contracting {excluded} away gave {} but producing over {remaining:?} gives {}",
                contracted.identity, produced.identity
            ));
        }
        if !export_holds_exactly {
            // The content scan transports the artifact; with an export that
            // does not hold exactly what is asked, it cannot tell the
            // contraction's content from the export's.
            return Ok(Some(format!(
                "the content scan depends on {}, which failed",
                checks::EXPORT_EXACT
            )));
        }
        self.transported_content(&contracted, &remaining).map(|()| None)
    }

    fn combine_refuses_incompatible(&self) -> Result<(), String> {
        let one = self.produce(&self.base(&[self.ids[0]]))?;
        let other = self.produce(&Inputs {
            configuration: &self.fixture.alternate_configuration,
            ..self.base(&[self.ids[0]])
        })?;
        let compatibility = self
            .primary
            .compatible(CompatibleParams {
                left: one.identity.clone(),
                right: other.identity.clone(),
            })
            .map_err(|error| describe_error("compatible", &error))?;
        match self.primary.combine(CombineParams {
            artifacts: vec![one.identity.clone(), other.identity.clone()],
        }) {
            Err(error) if error.code == ErrorCode::Incompatible => {
                let explanation = error.explanation.unwrap_or_default();
                if explanation.is_empty() || explanation != compatibility.explanation {
                    return Err(format!(
                        "combine's explanation {explanation:?} is not compatible's {:?}",
                        compatibility.explanation
                    ));
                }
                Ok(())
            }
            other => Err(format!(
                "combining two builds of {} with different configurations was answered with {other:?}",
                self.ids[0]
            )),
        }
    }

    fn combine_refused_whole(&self) -> Result<(), String> {
        let a = self.produce(&self.base(&[self.ids[0]]))?;
        let b = self.produce(&self.base(&[self.ids[1]]))?;
        for artifacts in [
            vec![a.identity.clone(), b.identity.clone()],
            vec![a.identity.clone()],
        ] {
            match self.primary.combine(CombineParams {
                artifacts: artifacts.clone(),
            }) {
                Err(error) if error.code == ErrorCode::NotComposable => {}
                other => {
                    return Err(format!("combine {artifacts:?} was answered with {other:?}"));
                }
            }
        }
        Ok(())
    }

    fn contract_rebuilds(&self) -> Result<(), String> {
        let produced = self.produce(&self.base(&[self.ids[0], self.ids[1]]))?;
        for excluded in [vec![self.ids[1].to_string()], Vec::new()] {
            match self.primary.contract(ContractParams {
                artifact: produced.identity.clone(),
                excluded: excluded.clone(),
                paths: None,
            }) {
                Ok(ContractOutcome::Rebuild { .. }) => {}
                other => {
                    return Err(format!(
                        "contract excluding {excluded:?} was answered with {other:?}"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Run the suite against the backends `factory` opens, over `fixture`, with
/// stores, bundles and records under `work_dir` (an empty directory the suite
/// owns).
pub fn run(
    factory: &dyn BackendFactory,
    fixture: &ConformanceFixture,
    work_dir: &Path,
) -> ConformanceReport {
    let mut report = ConformanceReport::default();
    let not_run = |report: &mut ConformanceReport, reason: &str| {
        for name in checks::COMMON.iter().skip(report.checks.len()) {
            report.checks.push(CheckResult {
                name,
                outcome: CheckOutcome::NotRun(reason.to_string()),
            });
        }
    };
    let ids: Vec<&str> = fixture.repositories.keys().map(String::as_str).collect();
    if ids.len() < 3 {
        report.record(
            checks::DESCRIBE,
            Err("the fixture needs at least three repositories".to_string()),
        );
        not_run(&mut report, "the fixture is unusable");
        return report;
    }
    let primary_store = work_dir.join("stores").join("primary");
    let primary = std::fs::create_dir_all(&primary_store)
        .map_err(|error| format!("{}: {error}", primary_store.display()))
        .and_then(|()| factory.open(&primary_store))
        .map(WireBackend::new);
    let records = RecordStore::open(work_dir.join("records")).map_err(|error| error.to_string());
    let (primary, records) = match (primary, records) {
        (Ok(primary), Ok(records)) => (primary, records),
        (Err(error), _) | (_, Err(error)) => {
            report.record(checks::DESCRIBE, Err(error));
            not_run(&mut report, "no backend could be opened");
            return report;
        }
    };
    let description = match primary.describe() {
        Ok(description) => description,
        Err(error) => {
            report.record(checks::DESCRIBE, Err(describe_error("describe", &error)));
            not_run(&mut report, "describe failed");
            return report;
        }
    };
    let describe_check = if !description.protocol_versions.contains(&PROTOCOL_VERSION) {
        Err(format!(
            "describe lists protocol versions {:?}, without {PROTOCOL_VERSION}",
            description.protocol_versions
        ))
    } else if !(1..=crate::protocol::SCHEMA_VERSION).contains(&description.schema_version) {
        Err(format!(
            "describe reports schema version {}, which this suite does not know (it knows 1 to \
             {})",
            description.schema_version,
            crate::protocol::SCHEMA_VERSION
        ))
    } else {
        Ok(())
    };
    report.backend = Some(description.clone());
    report.record(checks::DESCRIBE, describe_check);
    let suite = Suite {
        factory,
        fixture,
        work_dir: work_dir.to_path_buf(),
        primary,
        records,
        description: description.clone(),
        reuse: RefCell::new(Vec::new()),
        counter: RefCell::new(0),
        ids,
    };
    report.record(checks::VERSION_REFUSAL, suite.version_refusal());
    report.record(checks::UNKNOWN_OPERATION, suite.unknown_operation());
    report.record(checks::PRODUCE_DETERMINISTIC, suite.produce_deterministic());
    report.record(checks::IDENTITY_SEMANTIC, suite.identity_semantic());
    report.record(checks::IDENTITY_INCIDENTAL, suite.identity_incidental());
    // Recorded after every other check below has had its artifacts observed.
    let compatible = suite.compatible_explains();
    let export = suite.export_exact();
    let import = suite.import_verifies();
    let outcome = |result: Result<(), String>| match result {
        Ok(()) => CheckOutcome::Passed,
        Err(reason) => CheckOutcome::Failed(reason),
    };
    let mode_checks: Vec<(&'static str, CheckOutcome)> = match description.mode {
        CacheMode::Composable => vec![
            (
                checks::COMBINE_ORDER_INDEPENDENT,
                outcome(suite.combine_order_independent()),
            ),
            (
                checks::PRODUCE_EQUALS_COMBINED,
                outcome(suite.produce_equals_combined()),
            ),
            (
                checks::CONTRACT_EQUALS_PRODUCE,
                match suite.contract_equals_produce(export.is_ok()) {
                    Ok(None) => CheckOutcome::Passed,
                    Ok(Some(reason)) => CheckOutcome::NotRun(reason),
                    Err(reason) => CheckOutcome::Failed(reason),
                },
            ),
            (
                checks::COMBINE_REFUSES_INCOMPATIBLE,
                outcome(suite.combine_refuses_incompatible()),
            ),
        ],
        CacheMode::WholeWorkspace => vec![
            (
                checks::COMBINE_REFUSED_WHOLE,
                outcome(suite.combine_refused_whole()),
            ),
            (
                checks::CONTRACT_REBUILDS,
                outcome(suite.contract_rebuilds()),
            ),
        ],
    };
    let reuse = suite.reuse.borrow().clone();
    report.record(
        checks::IDENTITY_NOT_REUSED,
        if reuse.is_empty() {
            Ok(())
        } else {
            Err(reuse.join("; "))
        },
    );
    report.record(checks::COMPATIBLE_EXPLAINS, compatible);
    report.record(checks::EXPORT_EXACT, export);
    report.record(checks::IMPORT_VERIFIES, import);
    for (name, outcome) in mode_checks {
        report.checks.push(CheckResult { name, outcome });
    }
    report
}
