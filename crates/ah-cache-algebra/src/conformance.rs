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
//!
//! The checks a backend is held to follow the schema revision its `describe`
//! reports ([`checks::expected`]): revision 2 adds `contract`'s `paths` and
//! revision 3 `inspect` and `export`'s `delivery`. A backend reporting an
//! earlier revision is never sent what a later one added, exactly as Agent
//! Harbor never sends it.

use crate::CacheBackend;
use crate::client::{InProcessTransport, ProcessTransport, Transport, WireBackend};
use crate::digest::safe_relative_path;
use crate::digest::{bytes_address, contains, scan_tree};
use crate::protocol::{
    Artifact, BackendDescription, BundleBackend, BundleManifest, CONTRACT_PATHS_SCHEMA_VERSION,
    CacheMode, CombineParams, CompatibleParams, ContractOutcome, ContractParams, ContractPaths,
    DELIVERY_SCHEMA_VERSION, DeliveryParams, Difference, ErrorCode, ExportParams, ExportResult,
    ImportParams, InspectParams, Member, PROTOCOL_VERSION, ProduceParams, ProtocolError,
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
    use crate::protocol::{CONTRACT_PATHS_SCHEMA_VERSION, CacheMode, DELIVERY_SCHEMA_VERSION};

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
    /// Schema revision 2: `contract` refuses malformed `paths`
    /// (`unknown-repository`, `invalid-request`); a whole-workspace backend
    /// answers rebuild to `paths`; a composable one answers an artifact over
    /// the same repositories whose part for the cut repository is not the
    /// uncut part, deterministically, composing with `excluded`.
    pub const CONTRACT_PATHS: &str = "contract-paths-conforms";
    /// Schema revision 2, composable, with a fixture that declares a path
    /// subset: the cut artifact, transported, holds the kept directory's
    /// marker and none of the cut directories' (nor an excluded
    /// repository's).
    pub const CONTRACT_PATHS_CONTENT: &str = "contract-paths-cuts-by-content";
    /// Schema revision 3: `inspect` of a bundle reports the backend that
    /// wrote it, the tenant and exactly the exported artifacts (and, for a
    /// bundle that is not a delivery, no repositories, roots, restore entry
    /// or activation), and writes nothing the inspecting backend keeps.
    pub const INSPECT_REPORTS: &str = "inspect-reports-the-bundle";
    /// Schema revision 3: `inspect` refuses a bundle failing its digest with
    /// `bundle-invalid`.
    pub const INSPECT_VERIFIES: &str = "inspect-verifies-the-bundle";
    /// Schema revision 3: `export` with `delivery` is refused with
    /// `delivery-unsupported` writing nothing, or writes a delivery bundle
    /// whose `inspect` agrees with the export (the artifacts, exactly their
    /// repositories, a restore entry), that holds nothing of another
    /// repository of the layout, and that `inspect` refuses when it fails
    /// its digest.
    pub const EXPORT_DELIVERY: &str = "export-delivery-conforms";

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

    /// The checks of schema revision 3.
    pub const REVISION_3: [&str; 3] = [INSPECT_REPORTS, INSPECT_VERIFIES, EXPORT_DELIVERY];

    /// The checks of schema revision 1 a backend of `mode` must pass, in the
    /// order they are reported.
    pub fn for_mode(mode: CacheMode) -> Vec<&'static str> {
        let mut all = COMMON.to_vec();
        match mode {
            CacheMode::Composable => all.extend(COMPOSABLE),
            CacheMode::WholeWorkspace => all.extend(WHOLE_WORKSPACE),
        }
        all
    }

    /// Every check a backend of `mode` reporting schema revision
    /// `schema_version` must pass over a fixture that declares a path subset
    /// (`path_subset`) or not, in the order they are reported. A revision
    /// the suite does not know fails `describe-conforms`; its list is the
    /// one of the newest revision below it.
    pub fn expected(mode: CacheMode, schema_version: u32, path_subset: bool) -> Vec<&'static str> {
        let mut all = for_mode(mode);
        if schema_version >= CONTRACT_PATHS_SCHEMA_VERSION {
            all.push(CONTRACT_PATHS);
            if mode == CacheMode::Composable && path_subset {
                all.push(CONTRACT_PATHS_CONTENT);
            }
        }
        if schema_version >= DELIVERY_SCHEMA_VERSION {
            all.extend(REVISION_3);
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

/// A path subset of one repository of the fixture, for `contract`'s `paths`
/// (schema revision 2): directories of it, each holding a file that carries
/// a marker of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixturePathSubset {
    /// The repository (an id of [`ConformanceFixture::repositories`]).
    pub repository: String,
    /// Directory relative to the repository's root (`/`-separated, none
    /// inside another) → the marker its files carry. At least two: the
    /// suite keeps the first, in sorted order, and cuts the others away.
    pub directories: BTreeMap<String, String>,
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
    /// A path subset of one repository, for the content part of `paths`
    /// (schema revision 2). Without one, a composable backend's cut is
    /// checked by identity only (`contract-paths-cuts-by-content` is not
    /// expected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_subset: Option<FixturePathSubset>,
    /// Whether the layout at `workspace_root` is one the backend can deliver
    /// (`export`'s `delivery`, schema revision 3): every repository checked
    /// out at its `revision`, with whatever else the backend's delivery
    /// needs. When it is, `invalid-request` is no answer to a delivery;
    /// when it is not, a backend that writes deliveries may refuse this
    /// layout with `invalid-request`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deliverable: bool,
}

impl ConformanceFixture {
    /// A fixture of three plain directories (`alpha`, `beta`, `gamma`), each
    /// holding a source file with its marker, under `dir/workspace`, and a
    /// copy under `dir/relocated`; `alpha` also holds `packages/one` and
    /// `packages/two`, the fixture's path subset, each with a marker of its
    /// own. Any backend whose build carries its sources' bytes into its
    /// outputs, at their paths in the repository (the reference backends'
    /// synthetic builder), can run over it. Its layout is not deliverable
    /// (no Git checkouts).
    pub fn synthetic(dir: &Path) -> std::io::Result<Self> {
        let nonce = format!(
            "{:x}{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let subset_marker = |package: &str| format!("AH-NSP6-MARKER-{package}-{nonce}");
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
                if id == SYNTHETIC_SUBSET_REPOSITORY {
                    for package in SYNTHETIC_SUBSET_PACKAGES {
                        let dir = repo.join("packages").join(package);
                        std::fs::create_dir_all(&dir)?;
                        std::fs::write(
                            dir.join("lib.txt"),
                            format!("{package}\n{}\n", subset_marker(package)),
                        )?;
                    }
                }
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
            path_subset: Some(FixturePathSubset {
                repository: SYNTHETIC_SUBSET_REPOSITORY.to_string(),
                directories: SYNTHETIC_SUBSET_PACKAGES
                    .iter()
                    .map(|package| (format!("packages/{package}"), subset_marker(package)))
                    .collect(),
            }),
            deliverable: false,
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

/// One malformed `contract` with `paths` and the code that refuses it: the
/// case, the repositories excluded, the repository cut, its directories.
type PathsRefusal<'s> = (&'s str, &'s [&'s str], &'s str, Vec<&'s str>, ErrorCode);

/// The repository of the synthetic fixture's path subset.
const SYNTHETIC_SUBSET_REPOSITORY: &str = "alpha";
/// Its directories, `packages/<name>`.
const SYNTHETIC_SUBSET_PACKAGES: [&str; 2] = ["one", "two"];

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
    /// The checks the backend is held to ([`checks::expected`] of its mode
    /// and revision, and of the fixture); empty when `describe` did not
    /// answer.
    pub expected: Vec<&'static str>,
    /// Every check, in order.
    pub checks: Vec<CheckResult>,
}

impl ConformanceReport {
    /// Whether every check the backend is held to ran and passed.
    pub fn passed(&self) -> bool {
        self.backend.is_some()
            && !self.expected.is_empty()
            && self.expected.len() == self.checks.len()
            && self
                .expected
                .iter()
                .all(|name| self.outcome(name) == Some(&CheckOutcome::Passed))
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
        self.export_from(&self.primary, artifacts)
    }

    /// `export` of `artifacts` by `backend`, its digest checked.
    fn export_from(
        &self,
        backend: &Backend,
        artifacts: &[&Artifact],
    ) -> Result<ExportResult, String> {
        let destination = self.bundle_path()?;
        let identities: Vec<String> = artifacts.iter().map(|a| a.identity.clone()).collect();
        let result = backend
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
        let (target_store, bundle) = self.transport(artifact)?;
        let absent: Vec<&str> =
            self.ids.iter().copied().filter(|id| !present.contains(id)).collect();
        let in_store = self.markers_in_tree(&target_store, &self.ids)?;
        let in_bundle = self.markers_in_file(&bundle, &absent)?;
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

    /// Export `artifact` alone and import it into a fresh backend, which
    /// must make exactly it available (with parents that are its
    /// artifacts): the imported store and the bundle file.
    fn transport(&self, artifact: &Artifact) -> Result<(PathBuf, PathBuf), String> {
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
        Ok((target_store, PathBuf::from(exported.bundle)))
    }

    /// Which of `markers` (label → marker) are anywhere in `path`, a
    /// directory tree or one file.
    fn labelled_markers(
        &self,
        path: &Path,
        markers: &BTreeMap<String, String>,
    ) -> Result<BTreeSet<String>, String> {
        let mut found = BTreeSet::new();
        let mut look = |bytes: &[u8]| {
            for (label, marker) in markers {
                if contains(bytes, marker.as_bytes()) {
                    found.insert(label.clone());
                }
            }
        };
        if path.is_dir() {
            scan_tree(path, &mut |_, bytes| look(bytes))
                .map_err(|error| format!("scanning {}: {error}", path.display()))?;
        } else {
            look(&std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?);
        }
        Ok(found)
    }

    /// The identity of the backend, as a bundle's manifest names its writer.
    fn writer(&self) -> BundleBackend {
        BundleBackend {
            name: self.description.name.clone(),
            version: self.description.version.clone(),
            mode: self.description.mode,
        }
    }

    /// A copy of the bundle at `bundle` with its last byte flipped.
    fn tampered_copy(&self, bundle: &Path) -> Result<PathBuf, String> {
        let mut bytes =
            std::fs::read(bundle).map_err(|error| format!("{}: {error}", bundle.display()))?;
        let last = bytes.len().checked_sub(1).ok_or("the bundle is empty")?;
        bytes[last] ^= 0x01;
        let tampered = self.bundle_path()?;
        std::fs::write(&tampered, &bytes)
            .map_err(|error| format!("{}: {error}", tampered.display()))?;
        Ok(tampered)
    }

    /// `inspect` by `backend` of a bundle tampered with and of the intact
    /// bundle under another digest: both refused with `bundle-invalid`.
    fn inspect_refuses_tampering(
        &self,
        backend: &Backend,
        bundle: &Path,
        digest: &str,
    ) -> Result<(), String> {
        let tampered = self.tampered_copy(bundle)?;
        for (case, params) in [
            (
                "a tampered bundle",
                InspectParams {
                    bundle: tampered.display().to_string(),
                    digest: digest.to_string(),
                },
            ),
            (
                "the bundle under another digest",
                InspectParams {
                    bundle: bundle.display().to_string(),
                    digest: bytes_address(b"another bundle"),
                },
            ),
        ] {
            match backend.inspect(params) {
                Err(error) if error.code == ErrorCode::BundleInvalid => {}
                other => return Err(format!("inspect of {case} was answered with {other:?}")),
            }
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

    // ---- schema revision 2: `contract`'s `paths` -------------------------

    /// The repository the `paths` checks cut, the directory they keep and
    /// the directories they cut away (label → marker), from the fixture's
    /// path subset; without one, the first repository and `src`, with
    /// nothing to scan.
    #[allow(clippy::type_complexity)]
    fn path_subset(&self) -> Result<(&'a str, String, BTreeMap<String, String>), String> {
        let Some(subset) = &self.fixture.path_subset else {
            return Ok((self.ids[0], "src".to_string(), BTreeMap::new()));
        };
        let repository =
            self.ids.iter().copied().find(|id| *id == subset.repository).ok_or_else(|| {
                format!(
                    "the fixture's path subset is of {}, which is not one of its repositories",
                    subset.repository
                )
            })?;
        let directories: Vec<&String> = subset.directories.keys().collect();
        let nested = directories
            .iter()
            .any(|outer| directories.iter().any(|inner| inner.starts_with(&format!("{outer}/"))));
        if directories.len() < 2
            || nested
            || directories.iter().any(|dir| !safe_relative_path(dir) || dir.ends_with('/'))
        {
            return Err(format!(
                "the fixture's path subset needs at least two safe relative directories, none \
                 inside another: {directories:?}"
            ));
        }
        let kept = directories[0].clone();
        let cut = subset
            .directories
            .iter()
            .filter(|(dir, _)| **dir != kept)
            .map(|(dir, marker)| (dir.clone(), marker.clone()))
            .collect();
        Ok((repository, kept, cut))
    }

    fn contract_paths_call(
        &self,
        artifact: &Artifact,
        excluded: &[&str],
        repository: &str,
        keep: &[&str],
    ) -> Result<ContractOutcome, ProtocolError> {
        self.primary.contract(ContractParams {
            artifact: artifact.identity.clone(),
            excluded: excluded.iter().map(|id| id.to_string()).collect(),
            paths: Some(ContractPaths {
                repository: repository.to_string(),
                keep: keep.iter().map(|dir| dir.to_string()).collect(),
            }),
        })
    }

    fn contract_paths(&self) -> Result<(), String> {
        let (repository, kept, _) = self.path_subset()?;
        let other = *self.ids.iter().find(|id| **id != repository).ok_or("no other repository")?;
        let outside = *self
            .ids
            .iter()
            .find(|id| **id != repository && **id != other)
            .ok_or("no third repository")?;
        let both = self.produce(&self.base(&[repository, other]))?;
        // Malformed `paths` are refused, by every backend.
        let refusals: [PathsRefusal<'_>; 5] = [
            (
                "paths of a repository the artifact does not cover",
                &[],
                outside,
                vec![kept.as_str()],
                ErrorCode::UnknownRepository,
            ),
            (
                "paths of an excluded repository",
                &[repository],
                repository,
                vec![kept.as_str()],
                ErrorCode::InvalidRequest,
            ),
            (
                "no directory",
                &[],
                repository,
                Vec::new(),
                ErrorCode::InvalidRequest,
            ),
            (
                "unsorted directories",
                &[],
                repository,
                vec!["zz", "aa"],
                ErrorCode::InvalidRequest,
            ),
            (
                "a directory outside the repository",
                &[],
                repository,
                vec!["../escape"],
                ErrorCode::InvalidRequest,
            ),
        ];
        for (case, excluded, cut, keep, code) in refusals {
            match self.contract_paths_call(&both, excluded, cut, &keep) {
                Err(error) if error.code == code => {}
                answer => {
                    return Err(format!(
                        "contract with {case} was answered with {answer:?}, not {code}"
                    ));
                }
            }
        }
        let keep = [kept.as_str()];
        if self.description.mode == CacheMode::WholeWorkspace {
            for excluded in [&[][..], &[other][..]] {
                match self.contract_paths_call(&both, excluded, repository, &keep) {
                    Ok(ContractOutcome::Rebuild { .. }) => {}
                    answer => {
                        return Err(format!(
                            "a whole-workspace contract with paths (excluding {excluded:?}) was \
                             answered with {answer:?}"
                        ));
                    }
                }
            }
            return Ok(());
        }
        let contracted = |excluded: &[&str]| -> Result<Artifact, String> {
            match self
                .contract_paths_call(&both, excluded, repository, &keep)
                .map_err(|error| describe_error("contract with paths", &error))?
            {
                ContractOutcome::Contracted { artifact } => {
                    self.observe(&artifact);
                    Ok(artifact)
                }
                ContractOutcome::Rebuild { reason } => Err(format!(
                    "a composable contract with paths answered rebuild: {reason}"
                )),
            }
        };
        let cut = contracted(&[])?;
        if cut.members != both.members {
            return Err(format!(
                "cutting {repository} to {keep:?} changed the members from {:?} to {:?}",
                both.members.keys().collect::<Vec<_>>(),
                cut.members.keys().collect::<Vec<_>>()
            ));
        }
        let part = |artifact: &Artifact| -> Option<String> {
            artifact
                .parents
                .iter()
                .find(|part| part.members.contains_key(repository))
                .map(|part| part.identity.clone())
        };
        if cut.identity == both.identity || part(&cut).is_none() || part(&cut) == part(&both) {
            return Err(format!(
                "cutting {repository} to {keep:?} kept the uncut part: {} (part {:?}) against {} \
                 (part {:?})",
                cut.identity,
                part(&cut),
                both.identity,
                part(&both)
            ));
        }
        let again = contracted(&[])?;
        if again != cut {
            return Err(format!(
                "cutting twice gave {} and {}",
                cut.identity, again.identity
            ));
        }
        // With `excluded` too: the cut repository alone, not its uncut
        // artifact.
        let alone = contracted(&[other])?;
        let uncut = self.produce(&self.base(&[repository]))?;
        if alone.members.keys().collect::<Vec<_>>() != vec![repository]
            || alone.identity == uncut.identity
        {
            return Err(format!(
                "excluding {other} and cutting {repository} gave {} over {:?}; the uncut {repository} is {}",
                alone.identity,
                alone.members.keys().collect::<Vec<_>>(),
                uncut.identity
            ));
        }
        Ok(())
    }

    /// `Ok(None)`: passed; `Ok(Some(reason))`: could not run.
    fn contract_paths_content(&self, export_holds_exactly: bool) -> Result<Option<String>, String> {
        if !export_holds_exactly {
            return Ok(Some(format!(
                "the content scan depends on {}, which failed",
                checks::EXPORT_EXACT
            )));
        }
        let (repository, kept, cut) = self.path_subset()?;
        let subset = self.fixture.path_subset.as_ref().ok_or("no path subset")?;
        let other = *self.ids.iter().find(|id| **id != repository).ok_or("no other repository")?;
        let mut markers = subset.directories.clone();
        markers.insert(
            other.to_string(),
            self.fixture.repositories[other].marker.clone(),
        );
        // Vacuity guard: the uncut artifact, transported, holds every
        // directory's marker, so the scan can see them.
        let uncut = self.produce(&self.base(&[repository]))?;
        let (store, _) = self.transport(&uncut)?;
        let seen = self.labelled_markers(&store, &subset.directories)?;
        if seen.len() != subset.directories.len() {
            return Err(format!(
                "vacuous: the uncut {repository}, imported, holds the markers of {seen:?} only, so \
                 the scan cannot see the directories' content"
            ));
        }
        let both = self.produce(&self.base(&[repository, other]))?;
        let keep = [kept.as_str()];
        for excluded in [&[][..], &[other][..]] {
            let artifact = match self
                .contract_paths_call(&both, excluded, repository, &keep)
                .map_err(|error| describe_error("contract with paths", &error))?
            {
                ContractOutcome::Contracted { artifact } => artifact,
                ContractOutcome::Rebuild { reason } => {
                    return Err(format!(
                        "a composable contract with paths answered rebuild: {reason}"
                    ));
                }
            };
            self.observe(&artifact);
            let (store, bundle) = self.transport(&artifact)?;
            let mut found = self.labelled_markers(&store, &markers)?;
            found.extend(self.labelled_markers(&bundle, &markers)?);
            let mut wanted: BTreeSet<String> = BTreeSet::from([kept.clone()]);
            if excluded.is_empty() {
                wanted.insert(other.to_string());
            }
            let missing: Vec<&String> = wanted.iter().filter(|w| !found.contains(*w)).collect();
            let leaked: Vec<&String> = found
                .iter()
                .filter(|label| cut.contains_key(*label) || !wanted.contains(*label))
                .collect();
            if !missing.is_empty() || !leaked.is_empty() {
                return Err(format!(
                    "{repository} cut to {keep:?} (excluding {excluded:?}) arrived with the \
                     content of {leaked:?} and without that of {missing:?}"
                ));
            }
        }
        Ok(None)
    }

    // ---- schema revision 3: `inspect` and `export`'s `delivery` ----------

    /// The bundle of one artifact over the first repository, exported by a
    /// fresh backend whose store holds nothing else, so that what `inspect`
    /// reads of it does not depend on whether this backend's `export` holds
    /// exactly what is asked (`export-holds-exactly-the-requested`'s
    /// question).
    fn lone_bundle(&self) -> Result<(Artifact, ExportResult), String> {
        let (source, _) = self.fresh()?;
        let artifact = self.produce_on(&source, &self.base(&[self.ids[0]]))?;
        let exported = self.export_from(&source, &[&artifact])?;
        Ok((artifact, exported))
    }

    fn inspect_reports(&self) -> Result<(), String> {
        let (artifact, exported) = self.lone_bundle()?;
        // On a fresh backend, which has never held the artifact: `inspect`
        // reads a bundle before (or instead of) an import.
        let (target, target_store) = self.fresh()?;
        let manifest = target
            .inspect(InspectParams {
                bundle: exported.bundle.clone(),
                digest: exported.digest.clone(),
            })
            .map_err(|error| describe_error("inspect", &error))?;
        let expected = BundleManifest {
            backend: self.writer(),
            tenant: self.fixture.tenant.clone(),
            artifacts: vec![artifact.identity.clone()],
            repositories: Vec::new(),
            software: false,
            roots: Vec::new(),
            restore: None,
            activate: None,
        };
        if manifest != expected {
            return Err(format!(
                "inspect of the bundle of {} answered {manifest:?}, not {expected:?}",
                artifact.identity
            ));
        }
        // It wrote nothing the backend keeps: no content, no artifact.
        let leaked = self.markers_in_tree(&target_store, &self.ids)?;
        if !leaked.is_empty() {
            return Err(format!(
                "inspect left content of {leaked:?} in the inspecting backend's store"
            ));
        }
        match target.compatible(CompatibleParams {
            left: artifact.identity.clone(),
            right: artifact.identity.clone(),
        }) {
            Err(error) if error.code == ErrorCode::UnknownArtifact => {}
            other => {
                return Err(format!(
                    "after inspect the inspecting backend knows {}: {other:?}",
                    artifact.identity
                ));
            }
        }
        // Vacuity guard: the bundle inspected is one the backend imports,
        // with the artifact's content.
        target
            .import(ImportParams {
                bundle: exported.bundle,
                digest: exported.digest,
            })
            .map_err(|error| describe_error("importing the inspected bundle", &error))?;
        if !self.markers_in_tree(&target_store, &[self.ids[0]])?.contains(self.ids[0]) {
            return Err(format!(
                "vacuous: the marker of {} is not in the store that imported its bundle",
                self.ids[0]
            ));
        }
        Ok(())
    }

    fn inspect_verifies(&self) -> Result<(), String> {
        let (_, exported) = self.lone_bundle()?;
        let (target, target_store) = self.fresh()?;
        self.inspect_refuses_tampering(&target, Path::new(&exported.bundle), &exported.digest)?;
        let leaked = self.markers_in_tree(&target_store, &self.ids)?;
        if !leaked.is_empty() {
            return Err(format!(
                "refused inspects left content of {leaked:?} in the store"
            ));
        }
        // Vacuity guard: the intact bundle under its digest is inspected.
        target
            .inspect(InspectParams {
                bundle: exported.bundle,
                digest: exported.digest,
            })
            .map(|_| ())
            .map_err(|error| describe_error("inspect of the intact bundle", &error))
    }

    fn export_delivery(&self) -> Result<(), String> {
        let artifact = self.produce(&self.base(&[self.ids[0]]))?;
        let destination = self.bundle_path()?;
        let answer = self.primary.export(ExportParams {
            artifacts: vec![artifact.identity.clone()],
            destination: destination.display().to_string(),
            delivery: Some(DeliveryParams {
                workspace_root: self.fixture.workspace_root.display().to_string(),
            }),
        });
        let refused = |error: &ProtocolError| -> Result<(), String> {
            if destination.exists() {
                return Err(format!(
                    "a delivery refused with {error} wrote {}",
                    destination.display()
                ));
            }
            if error.message.trim().is_empty() {
                return Err(format!("the refusal {} gives no reason", error.code));
            }
            Ok(())
        };
        match answer {
            Err(error) if error.code == ErrorCode::DeliveryUnsupported => refused(&error),
            Err(error) if error.code == ErrorCode::InvalidRequest && !self.fixture.deliverable => {
                refused(&error)
            }
            Err(error) => Err(describe_error("export with delivery", &error)),
            Ok(exported) => self.check_delivery(&artifact, &destination, &exported),
        }
    }

    /// A delivery bundle `export` wrote for `artifact` at `destination`.
    fn check_delivery(
        &self,
        artifact: &Artifact,
        destination: &Path,
        exported: &ExportResult,
    ) -> Result<(), String> {
        if Path::new(&exported.bundle) != destination
            || exported.artifacts != vec![artifact.identity.clone()]
        {
            return Err(format!(
                "a delivery of [{}] to {} answered {exported:?}",
                artifact.identity,
                destination.display()
            ));
        }
        let actual = crate::digest::file_address(destination)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        if actual != exported.digest {
            return Err(format!(
                "export reported digest {} but the delivery's bytes are {actual}",
                exported.digest
            ));
        }
        // The backend that wrote it reads it as a delivery of exactly this.
        let manifest = self
            .primary
            .inspect(InspectParams {
                bundle: exported.bundle.clone(),
                digest: exported.digest.clone(),
            })
            .map_err(|error| describe_error("inspect of the delivery", &error))?;
        let repositories: Vec<String> = artifact.members.keys().cloned().collect();
        let mut problems = Vec::new();
        if manifest.backend != self.writer() {
            problems.push(format!("written by {:?}", manifest.backend));
        }
        if manifest.tenant != self.fixture.tenant {
            problems.push(format!("for the tenant {}", manifest.tenant));
        }
        if manifest.artifacts != exported.artifacts {
            problems.push(format!("of the artifacts {:?}", manifest.artifacts));
        }
        if manifest.repositories != repositories {
            problems.push(format!(
                "with the checkouts of {:?}, not {repositories:?}",
                manifest.repositories
            ));
        }
        match &manifest.restore {
            Some(restore) if safe_relative_path(&restore.entry) => {}
            other => problems.push(format!("with the restore entry {other:?}")),
        }
        let absolute = |path: &str| Path::new(path).is_absolute();
        if !manifest.roots.windows(2).all(|pair| pair[0] < pair[1])
            || manifest.roots.iter().any(|root| !absolute(&root.path))
        {
            problems.push(format!("with the roots {:?}", manifest.roots));
        }
        if manifest.activate.as_deref().is_some_and(|path| !absolute(path)) {
            problems.push(format!("activated by {:?}", manifest.activate));
        }
        if !problems.is_empty() {
            return Err(format!(
                "inspect reads the delivery of [{}] as one {}",
                artifact.identity,
                problems.join(", ")
            ));
        }
        // Nothing of another repository of the layout travels; the scan
        // reads the bundle's bytes as they are (vacuity: the delivered
        // repository's marker is seen).
        let markers: BTreeMap<String, String> = self
            .fixture
            .repositories
            .iter()
            .map(|(id, repository)| (id.clone(), repository.marker.clone()))
            .collect();
        let found = self.labelled_markers(destination, &markers)?;
        let leaked: Vec<&String> =
            found.iter().filter(|id| !artifact.members.contains_key(*id)).collect();
        if !leaked.is_empty() {
            return Err(format!(
                "the delivery of [{}] holds content of {leaked:?}",
                artifact.identity
            ));
        }
        if !found.contains(self.ids[0]) {
            return Err(format!(
                "vacuous: the marker of {} is not in its delivery, so the scan cannot see content",
                self.ids[0]
            ));
        }
        self.inspect_refuses_tampering(&self.primary, destination, &exported.digest)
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
    report.expected = checks::expected(
        description.mode,
        description.schema_version,
        fixture.path_subset.is_some(),
    );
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
    // The checks of later schema revisions, only for a backend that reports
    // one: a backend of an earlier revision is never sent `paths`, `inspect`
    // or `delivery`.
    let revision = description.schema_version;
    let mut revision_checks: Vec<(&'static str, CheckOutcome)> = Vec::new();
    if revision >= CONTRACT_PATHS_SCHEMA_VERSION {
        revision_checks.push((checks::CONTRACT_PATHS, outcome(suite.contract_paths())));
        if description.mode == CacheMode::Composable && fixture.path_subset.is_some() {
            revision_checks.push((
                checks::CONTRACT_PATHS_CONTENT,
                match suite.contract_paths_content(export.is_ok()) {
                    Ok(None) => CheckOutcome::Passed,
                    Ok(Some(reason)) => CheckOutcome::NotRun(reason),
                    Err(reason) => CheckOutcome::Failed(reason),
                },
            ));
        }
    }
    if revision >= DELIVERY_SCHEMA_VERSION {
        revision_checks.push((checks::INSPECT_REPORTS, outcome(suite.inspect_reports())));
        revision_checks.push((checks::INSPECT_VERIFIES, outcome(suite.inspect_verifies())));
        revision_checks.push((checks::EXPORT_DELIVERY, outcome(suite.export_delivery())));
    }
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
    for (name, outcome) in mode_checks.into_iter().chain(revision_checks) {
        report.checks.push(CheckResult { name, outcome });
    }
    report
}
