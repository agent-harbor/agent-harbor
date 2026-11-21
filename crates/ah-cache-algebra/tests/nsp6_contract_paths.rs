// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP6: `contract` with `paths` (cache-backend schema revision 2) cuts a
//! composable artifact's monorepo entry to the directories of a path subset
//! (`specs/Named-Starting-Points.md` § "Monorepo path subsets (NSP6)").
//!
//! No mocks: the shipped reference backends over stores on the real
//! filesystem. The builder here is a real builder of the composable kind
//! (`Builder`): like the production `RepositoryRecipeBuilder` it stores each
//! repository's directory after its build, and its "build" writes each
//! package's output marker (the uppercase form of the package's source
//! marker) into the package's `target/`, so a byte derived from a package is
//! told apart from its source by content.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::digest::copy_tree;
use ah_cache_algebra::protocol::*;
use ah_cache_algebra::reference::{
    BuildOutcome, BuildRequest, Builder, RecipeBuilder, StoreBackend,
};
use std::collections::BTreeMap;
use std::path::Path;

const PACKAGES: [&str; 3] = ["alpha", "beta", "gamma"];

/// The content of the plain repository `other`.
const OTHER: &str = "nsp6-other-repository";

/// Each repository's directory with a `target/out.txt` per package holding
/// the uppercase form of the package's `src.txt`.
struct PackageBuilder;

impl Builder for PackageBuilder {
    fn id(&self) -> String {
        "nsp6-packages@1".to_string()
    }

    fn build(&self, request: &BuildRequest<'_>, outputs: &Path) -> Result<BuildOutcome, String> {
        let mut outcome = BuildOutcome::default();
        for (id, member) in request.members {
            let target = outputs.join(id);
            copy_tree(
                &request.workspace_root.join(&member.path),
                &target,
                &[".git"],
            )
            .map_err(|error| error.to_string())?;
            let packages = target.join("packages");
            if packages.is_dir() {
                for entry in std::fs::read_dir(&packages).map_err(|e| e.to_string())? {
                    let dir = entry.map_err(|e| e.to_string())?.path();
                    let source =
                        std::fs::read_to_string(dir.join("src.txt")).map_err(|e| e.to_string())?;
                    std::fs::create_dir_all(dir.join("target")).map_err(|e| e.to_string())?;
                    std::fs::write(dir.join("target/out.txt"), source.to_uppercase())
                        .map_err(|e| e.to_string())?;
                }
            }
            outcome.configurations.insert(id.clone(), request.configuration.clone());
        }
        Ok(outcome)
    }
}

/// A workspace with the monorepo `mono` (three packages, `libs/core`, a root
/// manifest) and the plain repository `other`.
struct Fixture {
    root: tempfile::TempDir,
    store: tempfile::TempDir,
}

fn marker(package: &str) -> String {
    format!("nsp6-src-{package}")
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().expect("root");
    let mono = root.path().join("mono");
    for package in PACKAGES {
        let dir = mono.join("packages").join(package);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("src.txt"), marker(package)).unwrap();
    }
    std::fs::create_dir_all(mono.join("libs/core")).unwrap();
    std::fs::write(mono.join("libs/core/core.txt"), "core").unwrap();
    std::fs::write(mono.join("Manifest.toml"), "members = [\"packages/*\"]").unwrap();
    std::fs::create_dir_all(root.path().join("other")).unwrap();
    std::fs::write(root.path().join("other/other.txt"), OTHER).unwrap();
    Fixture {
        root,
        store: tempfile::tempdir().expect("store"),
    }
}

fn members(ids: &[&str]) -> BTreeMap<String, Member> {
    ids.iter()
        .map(|id| {
            (
                id.to_string(),
                Member {
                    revision: "a".repeat(40),
                    path: id.to_string(),
                },
            )
        })
        .collect()
}

fn produce(backend: &StoreBackend, fixture: &Fixture, ids: &[&str]) -> Artifact {
    backend
        .produce(ProduceParams {
            tenant: "org".to_string(),
            members: members(ids),
            configuration: serde_json::Map::new(),
            toolchain: BTreeMap::new(),
            workspace_root: fixture.root.path().display().to_string(),
        })
        .expect("produce")
}

fn keep(dirs: &[&str]) -> ContractPaths {
    ContractPaths {
        repository: "mono".to_string(),
        keep: dirs.iter().map(|d| d.to_string()).collect(),
    }
}

fn contract(
    backend: &StoreBackend,
    artifact: &str,
    excluded: &[&str],
    paths: Option<ContractPaths>,
) -> Result<ContractOutcome, ProtocolError> {
    backend.contract(ContractParams {
        artifact: artifact.to_string(),
        excluded: excluded.iter().map(|id| id.to_string()).collect(),
        paths,
    })
}

/// Every file below `dir`, relative, and the concatenation of their bytes.
fn files(dir: &Path) -> (Vec<String>, String) {
    let mut names = Vec::new();
    let mut bytes = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                names.push(path.strip_prefix(dir).unwrap().display().to_string());
                bytes.push_str(&String::from_utf8_lossy(&std::fs::read(&path).unwrap()));
            }
        }
    }
    names.sort();
    (names, bytes)
}

/// Export `artifact` and import it into a fresh composable backend over an
/// empty store: what it imported, and that store.
fn imported(backend: &StoreBackend, artifact: &str) -> (Vec<Artifact>, tempfile::TempDir) {
    let staging = tempfile::tempdir().unwrap();
    let exported = backend
        .export(ExportParams {
            artifacts: vec![artifact.to_string()],
            destination: staging.path().join("b.bundle").display().to_string(),
            delivery: None,
        })
        .expect("export");
    let fresh = tempfile::tempdir().unwrap();
    let target = StoreBackend::composable(fresh.path(), Box::new(PackageBuilder)).unwrap();
    let result = target
        .import(ImportParams {
            bundle: exported.bundle,
            digest: exported.digest,
        })
        .expect("import verifies the cut entry's identity and digest");
    (result.artifacts, fresh)
}

/// The bytes of every file of the store `dir`.
fn bytes(dir: &tempfile::TempDir) -> String {
    files(dir.path()).1
}

/// The cut entry holds exactly the cone of the kept directories: the kept
/// packages and inputs in full, the root's files, nothing of another
/// package; it has its own identity, is deterministic, and travels.
#[test]
fn composable_contract_cuts_a_repository_to_its_paths() {
    let fixture = fixture();
    let backend = StoreBackend::composable(fixture.store.path(), Box::new(PackageBuilder)).unwrap();
    let whole = produce(&backend, &fixture, &["mono"]);
    // Vacuity guard: the whole artifact holds every package's output.
    let (_, store) = imported(&backend, &whole.identity);
    let everything = bytes(&store);
    for package in PACKAGES {
        assert!(
            everything.contains(&marker(package).to_uppercase()),
            "{package}"
        );
    }

    let paths = keep(&["libs/core", "packages/alpha"]);
    let ContractOutcome::Contracted { artifact: cut } =
        contract(&backend, &whole.identity, &[], Some(paths.clone())).expect("contract")
    else {
        panic!("a composable backend cuts to paths");
    };
    assert_ne!(cut.identity, whole.identity);
    assert_eq!(
        cut.members, whole.members,
        "the repository is kept, in part"
    );
    let again = contract(&backend, &whole.identity, &[], Some(paths.clone())).unwrap();
    assert_eq!(
        again,
        ContractOutcome::Contracted {
            artifact: cut.clone()
        }
    );

    let (artifacts, store) = imported(&backend, &cut.identity);
    assert_eq!(
        artifacts.iter().map(|a| &a.identity).collect::<Vec<_>>(),
        [&cut.identity]
    );
    let content = bytes(&store);
    assert!(
        content.contains(&marker("alpha").to_uppercase()),
        "the kept package's output"
    );
    for excluded in ["beta", "gamma"] {
        assert!(
            !content.contains(&marker(excluded)),
            "{excluded}'s source is cut away"
        );
        assert!(
            !content.contains(&marker(excluded).to_uppercase()),
            "{excluded}'s output is cut away"
        );
    }
    // Exactly the cone: the kept directories in full and the root's files.
    let (names, _) = files(store.path());
    let mut outputs: Vec<&str> = names
        .iter()
        .filter_map(|name| name.split_once("/outputs/").map(|(_, rest)| rest))
        .collect();
    outputs.sort();
    assert_eq!(
        outputs,
        [
            "Manifest.toml",
            "libs/core/core.txt",
            "packages/alpha/src.txt",
            "packages/alpha/target/out.txt"
        ]
    );

    // The cut part is not interchangeable with the whole.
    let compatibility = backend
        .compatible(CompatibleParams {
            left: whole.identity.clone(),
            right: cut.identity.clone(),
        })
        .unwrap();
    assert!(!compatibility.compatible);
    assert!(
        compatibility.explanation.iter().any(|d| d.input == "paths"),
        "{compatibility:?}"
    );
}

/// With several repositories, `excluded` removes whole repositories and
/// `paths` cuts the monorepo; the other remaining repository is kept whole.
#[test]
fn excluded_repositories_and_paths_compose() {
    let fixture = fixture();
    let backend = StoreBackend::composable(fixture.store.path(), Box::new(PackageBuilder)).unwrap();
    let both = produce(&backend, &fixture, &["mono", "other"]);
    let ContractOutcome::Contracted { artifact } = contract(
        &backend,
        &both.identity,
        &["other"],
        Some(keep(&["packages/beta"])),
    )
    .unwrap() else {
        panic!("contracted");
    };
    assert_eq!(artifact.members.keys().collect::<Vec<_>>(), ["mono"]);
    let content = bytes(&imported(&backend, &artifact.identity).1);
    assert!(content.contains(&marker("beta").to_uppercase()));
    assert!(!content.contains(&marker("alpha").to_uppercase()));
    assert!(!content.contains(OTHER), "the excluded repository is gone");

    let ContractOutcome::Contracted { artifact: kept } = contract(
        &backend,
        &both.identity,
        &[],
        Some(keep(&["packages/beta"])),
    )
    .unwrap() else {
        panic!("contracted");
    };
    assert_eq!(kept.members.keys().collect::<Vec<_>>(), ["mono", "other"]);
    let content = bytes(&imported(&backend, &kept.identity).1);
    assert!(
        content.contains(OTHER),
        "the other repository is kept whole"
    );
    assert!(!content.contains(&marker("gamma").to_uppercase()));
}

/// A whole-workspace backend cannot cut an artifact: it answers rebuild.
#[test]
fn whole_workspace_contract_with_paths_answers_rebuild() {
    let fixture = fixture();
    let backend =
        StoreBackend::whole_workspace(fixture.store.path(), Box::new(RecipeBuilder)).unwrap();
    let whole = produce(&backend, &fixture, &["mono"]);
    let outcome = contract(
        &backend,
        &whole.identity,
        &[],
        Some(keep(&["packages/alpha"])),
    );
    assert!(
        matches!(outcome, Ok(ContractOutcome::Rebuild { .. })),
        "{outcome:?}"
    );
}

/// Malformed `paths` are refused: a repository the artifact does not cover,
/// one that is also excluded, and directories that are not sorted, unique
/// and safe.
#[test]
fn malformed_paths_are_refused() {
    let fixture = fixture();
    let backend = StoreBackend::composable(fixture.store.path(), Box::new(PackageBuilder)).unwrap();
    let both = produce(&backend, &fixture, &["mono", "other"]);
    let error = |excluded: &[&str], paths: ContractPaths| {
        contract(&backend, &both.identity, excluded, Some(paths)).expect_err("refused")
    };
    let mut elsewhere = keep(&["packages/alpha"]);
    elsewhere.repository = "nowhere".to_string();
    assert_eq!(error(&[], elsewhere).code, ErrorCode::UnknownRepository);
    assert_eq!(
        error(&["mono"], keep(&["packages/alpha"])).code,
        ErrorCode::InvalidRequest
    );
    for bad in [
        vec!["packages/beta", "packages/alpha"],
        vec!["packages/alpha", "packages/alpha"],
        vec!["../escape"],
        vec!["/absolute"],
        vec!["packages/alpha/"],
        vec![],
    ] {
        assert_eq!(
            error(&[], keep(&bad)).code,
            ErrorCode::InvalidRequest,
            "{bad:?}"
        );
    }
    // The control: the same request well formed is answered.
    assert!(
        contract(
            &backend,
            &both.identity,
            &[],
            Some(keep(&["packages/alpha"]))
        )
        .is_ok()
    );
}

/// The reference backends report schema revision 2, which carries `paths`.
#[test]
fn reference_backends_report_the_paths_revision() {
    let fixture = fixture();
    let backend = StoreBackend::composable(fixture.store.path(), Box::new(PackageBuilder)).unwrap();
    let described = backend.describe().unwrap();
    assert!(described.schema_version >= CONTRACT_PATHS_SCHEMA_VERSION);
}

/// A factory whose backends are the shipped composable reference backend
/// with `describe` reporting schema revision `revision`: what a backend
/// written against an earlier (or a later) revision of the contract answers.
struct ReportingRevision(u32);

/// The reference backend's transport, with the revision rewritten.
struct RevisionTransport {
    inner: Box<dyn ah_cache_algebra::client::Transport>,
    revision: u32,
}

impl ah_cache_algebra::client::Transport for RevisionTransport {
    fn exchange(&self, request: &serde_json::Value) -> Result<serde_json::Value, String> {
        let mut response = self.inner.exchange(request)?;
        if let Some(reported) = response.pointer_mut("/result/schema_version") {
            *reported = serde_json::json!(self.revision);
        }
        Ok(response)
    }
}

impl ah_cache_algebra::conformance::BackendFactory for ReportingRevision {
    fn open(&self, store: &Path) -> Result<Box<dyn ah_cache_algebra::client::Transport>, String> {
        let inner = ah_cache_algebra::conformance::InProcessFactory(|store: &Path| {
            StoreBackend::composable(
                store,
                Box::new(ah_cache_algebra::reference::SyntheticBuilder),
            )
        })
        .open(store)?;
        Ok(Box::new(RevisionTransport {
            inner,
            revision: self.0,
        }))
    }
}

/// The conformance suite knows schema revisions 1 and 2: a backend written
/// against revision 1 (which never receives `paths`) still conforms, and one
/// reporting a revision the suite does not know fails `describe-conforms`.
#[test]
fn conformance_suite_knows_revisions_one_and_two() {
    use ah_cache_algebra::conformance::{CheckOutcome, ConformanceFixture, checks, run};
    let outcome = |revision: u32| {
        let dir = tempfile::tempdir().unwrap();
        let fixture = ConformanceFixture::synthetic(&dir.path().join("fixture")).unwrap();
        run(
            &ReportingRevision(revision),
            &fixture,
            &dir.path().join("suite"),
        )
    };
    for known in [1, SCHEMA_VERSION] {
        let report = outcome(known);
        assert_eq!(
            report.backend.as_ref().map(|backend| backend.schema_version),
            Some(known)
        );
        assert!(
            report.passed(),
            "revision {known}: {:?}",
            report.not_passed()
        );
    }
    let report = outcome(SCHEMA_VERSION + 1);
    assert!(
        matches!(
            report.outcome(checks::DESCRIBE),
            Some(CheckOutcome::Failed(reason)) if reason.contains("does not know")
        ),
        "{:?}",
        report.outcome(checks::DESCRIBE)
    );
    assert!(!report.passed());
}
