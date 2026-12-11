// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP6 and NSP7: the conformance suite holds a backend to the laws of the
//! schema revision it reports (`specs/Named-Starting-Points.md` § "Cache
//! algebra" → "Conformance suite"): revision 2's `contract` with `paths`,
//! revision 3's `inspect` and `export` with `delivery`; and it never sends
//! what a later revision added to a backend reporting an earlier one.
//!
//! # Mocks
//!
//! - `allowed_mocks`: `DeliveringBackend`, a test backend that writes
//!   delivery bundles. Justification: the shipped backends refuse `delivery`
//!   (`delivery-unsupported`, by the spec), and the one backend that writes
//!   deliveries, the Reprobuild backend, needs a Reprobuild workspace, a
//!   development shell and a Nix closure of hundreds of megabytes per export
//!   (its own NSP7 tests deliver to a VM). The suite's checks of a delivery
//!   that was written (the manifest `inspect` reads agrees with the export,
//!   nothing of another repository travels, a tampered delivery is refused)
//!   would otherwise never be shown to accept a conforming delivery or to
//!   reject a broken one. It is the shipped composable reference backend
//!   for every operation, plus a delivery bundle of its own simple format
//!   (the artifact's reference bundle, the delivered checkouts' files and a
//!   restore entry). Each broken variant changes one rule: it delivers
//!   every repository of the layout, or its `inspect` reads a delivery as
//!   restoring into roots that are unsorted, named twice or relative.
//! - `allowed_mocks`: `OlderRevision`, a transport over the shipped
//!   composable reference backend that reports an earlier schema revision
//!   and answers what that revision did not define as a backend of it would
//!   (`inspect` is an unknown operation, `paths` and `delivery` are unknown
//!   parameters). Justification: no backend of an earlier revision exists
//!   any more (the shipped ones report 3); the property is what the suite
//!   sends such a backend, which the transport records.
//!
//! Everything else is real: stores, bundles and the fixture on the real
//! filesystem, the wire form for every request.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::client::Transport;
use ah_cache_algebra::conformance::{
    BackendFactory, CheckOutcome, ConformanceFixture, ConformanceReport, InProcessFactory, checks,
    run,
};
use ah_cache_algebra::digest::file_address;
use ah_cache_algebra::protocol::*;
use ah_cache_algebra::reference::{StoreBackend, SyntheticBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const DELIVERY_MAGIC: &[u8] = b"AH-TEST-DELIVERY 1\n";

/// What `DeliveringBackend`'s delivery bundle says of itself.
#[derive(Serialize, Deserialize)]
struct Envelope {
    tenant: String,
    artifacts: Vec<String>,
    workspace_root: String,
    /// Repository id → its files (path relative to it → text).
    checkouts: BTreeMap<String, BTreeMap<String, String>>,
    /// The digest of the reference bundle that follows the envelope.
    inner_digest: String,
}

/// The shipped composable reference backend, writing delivery bundles.
struct DeliveringBackend {
    inner: StoreBackend,
    /// The broken variant: every repository of the layout travels.
    leaks_layout: bool,
    /// The roots its `inspect` reads a delivery as restoring into.
    roots: Roots,
}

/// The roots a [`DeliveringBackend`] reports for a delivery. The manifest's
/// roots are absolute and sorted, by role and then path (the role order is
/// that of [`RootRole`]'s variants: workspace, store, action-cache,
/// software, home).
#[derive(Clone, Copy, Debug)]
enum Roots {
    /// The delivery's workspace root alone.
    Workspace,
    /// The workspace root and a store root, in that order: sorted.
    WorkspaceAndStore,
    /// The same two roots, the store's first: unsorted.
    StoreFirst,
    /// The workspace root twice: not strictly sorted.
    WorkspaceTwice,
    /// The workspace root and a relative store root.
    RelativeStore,
}

impl Roots {
    fn of(self, workspace_root: &str) -> Vec<BundleRoot> {
        let root = |role, path: &str| BundleRoot {
            role,
            path: path.to_string(),
        };
        let workspace = root(RootRole::Workspace, workspace_root);
        let store = root(RootRole::Store, "/nix/store");
        match self {
            Roots::Workspace => vec![workspace],
            Roots::WorkspaceAndStore => vec![workspace, store],
            Roots::StoreFirst => vec![store, workspace],
            Roots::WorkspaceTwice => vec![workspace.clone(), workspace],
            Roots::RelativeStore => vec![workspace, root(RootRole::Store, "nix/store")],
        }
    }
}

fn protocol(code: ErrorCode, message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(code, message)
}

/// Every file below `dir` (relative path → text), `.git` skipped.
fn files(dir: &Path) -> Result<BTreeMap<String, String>, ProtocolError> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let entries = std::fs::read_dir(&next)
            .map_err(|e| protocol(ErrorCode::Internal, format!("{}: {e}", next.display())))?;
        for entry in entries {
            let path = entry.map_err(|e| protocol(ErrorCode::Internal, e.to_string()))?.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name != ".git") {
                    stack.push(path);
                }
            } else {
                let text = std::fs::read_to_string(&path).map_err(|e| {
                    protocol(ErrorCode::Internal, format!("{}: {e}", path.display()))
                })?;
                let relative = path.strip_prefix(dir).unwrap().display().to_string();
                out.insert(relative, text);
            }
        }
    }
    Ok(out)
}

impl DeliveringBackend {
    fn export_delivery(
        &self,
        params: ExportParams,
        delivery: &DeliveryParams,
    ) -> Result<ExportResult, ProtocolError> {
        let store = self.inner.store();
        let mut artifacts = params.artifacts.clone();
        artifacts.sort();
        artifacts.dedup();
        let mut members = BTreeMap::new();
        let mut tenants = BTreeSet::new();
        for identity in &artifacts {
            for entry in store.artifact(identity)?.entries {
                let manifest = store.entry(&entry)?;
                tenants.insert(manifest.tenant);
                members.extend(manifest.members);
            }
        }
        let root = PathBuf::from(&delivery.workspace_root);
        let mut checkouts = BTreeMap::new();
        if self.leaks_layout {
            for entry in std::fs::read_dir(&root)
                .map_err(|e| protocol(ErrorCode::InvalidRequest, e.to_string()))?
            {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                checkouts.insert(name, files(&path)?);
            }
        } else {
            for (id, member) in &members {
                checkouts.insert(id.clone(), files(&root.join(&member.path))?);
            }
        }
        let scratch = store.scratch()?;
        let inner_path = scratch.path().join("inner.bundle");
        let inner = self.inner.export(ExportParams {
            artifacts: artifacts.clone(),
            destination: inner_path.display().to_string(),
            delivery: None,
        })?;
        let envelope = Envelope {
            tenant: tenants.into_iter().next().unwrap_or_default(),
            artifacts: artifacts.clone(),
            workspace_root: delivery.workspace_root.clone(),
            checkouts,
            inner_digest: inner.digest,
        };
        let mut bytes = DELIVERY_MAGIC.to_vec();
        bytes.extend(serde_json::to_vec(&envelope).unwrap());
        bytes.push(b'\n');
        bytes.extend(std::fs::read(&inner_path).unwrap());
        std::fs::write(&params.destination, &bytes)
            .map_err(|e| protocol(ErrorCode::Internal, e.to_string()))?;
        Ok(ExportResult {
            bundle: params.destination.clone(),
            digest: file_address(Path::new(&params.destination)).unwrap(),
            artifacts,
        })
    }

    fn inspect_delivery(&self, params: &InspectParams) -> Result<BundleManifest, ProtocolError> {
        let path = Path::new(&params.bundle);
        let actual =
            file_address(path).map_err(|e| protocol(ErrorCode::BundleInvalid, e.to_string()))?;
        if actual != params.digest {
            return Err(protocol(
                ErrorCode::BundleInvalid,
                format!("the bundle's digest is {actual}, not {}", params.digest),
            ));
        }
        let bytes = std::fs::read(path).unwrap();
        let rest = &bytes[DELIVERY_MAGIC.len()..];
        let newline = rest
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(|| protocol(ErrorCode::BundleInvalid, "no envelope"))?;
        let envelope: Envelope = serde_json::from_slice(&rest[..newline])
            .map_err(|e| protocol(ErrorCode::BundleInvalid, e.to_string()))?;
        // The backend's own validity check: the reference bundle inside.
        let scratch = self.inner.store().scratch()?;
        let inner_path = scratch.path().join("inner.bundle");
        std::fs::write(&inner_path, &rest[newline + 1..]).unwrap();
        let inner = self.inner.inspect(InspectParams {
            bundle: inner_path.display().to_string(),
            digest: envelope.inner_digest.clone(),
        })?;
        if inner.artifacts != envelope.artifacts || inner.tenant != envelope.tenant {
            return Err(protocol(
                ErrorCode::BundleInvalid,
                "the envelope does not describe the bundle it carries",
            ));
        }
        Ok(BundleManifest {
            backend: inner.backend,
            tenant: envelope.tenant,
            artifacts: envelope.artifacts,
            repositories: envelope.checkouts.keys().cloned().collect(),
            software: false,
            roots: self.roots.of(&envelope.workspace_root),
            restore: Some(RestoreEntry {
                entry: "restore.sh".to_string(),
                requires: vec!["sh".to_string()],
            }),
            activate: None,
        })
    }
}

impl CacheBackend for DeliveringBackend {
    fn describe(&self) -> Result<BackendDescription, ProtocolError> {
        self.inner.describe()
    }
    fn produce(&self, params: ProduceParams) -> Result<Artifact, ProtocolError> {
        self.inner.produce(params)
    }
    fn combine(&self, params: CombineParams) -> Result<Artifact, ProtocolError> {
        self.inner.combine(params)
    }
    fn compatible(&self, params: CompatibleParams) -> Result<Compatibility, ProtocolError> {
        self.inner.compatible(params)
    }
    fn contract(&self, params: ContractParams) -> Result<ContractOutcome, ProtocolError> {
        self.inner.contract(params)
    }
    fn export(&self, params: ExportParams) -> Result<ExportResult, ProtocolError> {
        match params.delivery.clone() {
            Some(delivery) => self.export_delivery(params, &delivery),
            None => self.inner.export(params),
        }
    }
    fn import(&self, params: ImportParams) -> Result<ImportResult, ProtocolError> {
        self.inner.import(params)
    }
    fn inspect(&self, params: InspectParams) -> Result<BundleManifest, ProtocolError> {
        let head = std::fs::read(&params.bundle)
            .map(|bytes| bytes.starts_with(DELIVERY_MAGIC))
            .unwrap_or(false);
        if head {
            self.inspect_delivery(&params)
        } else {
            self.inner.inspect(params)
        }
    }
}

fn composable(store: &Path) -> Result<StoreBackend, ProtocolError> {
    StoreBackend::composable(store, Box::new(SyntheticBuilder))
}

fn suite(factory: &dyn BackendFactory) -> ConformanceReport {
    let dir = tempfile::tempdir().expect("dir");
    let fixture = ConformanceFixture::synthetic(&dir.path().join("fixture")).expect("fixture");
    run(factory, &fixture, &dir.path().join("suite"))
}

fn summary(report: &ConformanceReport) -> String {
    report
        .checks
        .iter()
        .map(|check| format!("{}: {:?}", check.name, check.outcome))
        .collect::<Vec<_>>()
        .join("\n")
}

fn failed(report: &ConformanceReport) -> BTreeSet<&'static str> {
    report
        .checks
        .iter()
        .filter(|check| matches!(check.outcome, CheckOutcome::Failed(_)))
        .map(|check| check.name)
        .collect()
}

/// The requests a backend received, by every transport its factory opened.
type Requests = Rc<RefCell<Vec<Value>>>;

/// A transport that records every request, and with `revision` set answers
/// as a backend of that schema revision does.
struct Recording {
    inner: Box<dyn Transport>,
    revision: Option<u32>,
    requests: Requests,
}

impl Transport for Recording {
    fn exchange(&self, request: &Value) -> Result<Value, String> {
        self.requests.borrow_mut().push(request.clone());
        let operation = request["operation"].as_str().unwrap_or_default().to_string();
        let refuse = |code: &str, message: &str| {
            Ok(json!({
                "protocol_version": PROTOCOL_VERSION,
                "operation": operation,
                "error": { "code": code, "message": message },
            }))
        };
        if let Some(revision) = self.revision {
            if revision < DELIVERY_SCHEMA_VERSION && operation == "inspect" {
                return refuse(
                    "unknown-operation",
                    "inspect is not an operation of version 1",
                );
            }
            if revision < DELIVERY_SCHEMA_VERSION && request["params"].get("delivery").is_some() {
                return refuse("invalid-request", "unknown field `delivery`");
            }
            if revision < CONTRACT_PATHS_SCHEMA_VERSION && request["params"].get("paths").is_some()
            {
                return refuse("invalid-request", "unknown field `paths`");
            }
        }
        let mut response = self.inner.exchange(request)?;
        if let (Some(revision), Some(reported)) = (
            self.revision,
            response.pointer_mut("/result/schema_version"),
        ) {
            *reported = json!(revision);
        }
        Ok(response)
    }
}

/// Backends of `inner`, recorded, as backends of `revision` when it is set.
struct RecordingFactory<F> {
    inner: F,
    revision: Option<u32>,
    requests: Requests,
}

impl<F: BackendFactory> BackendFactory for RecordingFactory<F> {
    fn open(&self, store: &Path) -> Result<Box<dyn Transport>, String> {
        Ok(Box::new(Recording {
            inner: self.inner.open(store)?,
            revision: self.revision,
            requests: self.requests.clone(),
        }))
    }
}

/// The operations of `requests` that carry what a revision added:
/// `inspect`, `export` with `delivery`, `contract` with `paths`.
fn later_revision_requests(requests: &[Value]) -> BTreeSet<&'static str> {
    let mut found = BTreeSet::new();
    for request in requests {
        let params = &request["params"];
        match request["operation"].as_str() {
            Some("inspect") => {
                found.insert("inspect");
            }
            Some("export") if params.get("delivery").is_some() => {
                found.insert("delivery");
            }
            Some("contract") if params.get("paths").is_some() => {
                found.insert("paths");
            }
            _ => {}
        }
    }
    found
}

/// The suite holds a revision-3 backend to the laws of `inspect` and of
/// `export` with `delivery`, and to revision 2's `paths`. The shipped
/// backends pass every check they are held to (a delivery is refused with
/// `delivery-unsupported`, which is a conforming answer); a backend that
/// writes deliveries passes through the other branch, its delivery read back
/// by `inspect`; that backend delivering the whole layout fails
/// `export-delivery-conforms` alone.
/// @tag nsp7
/// @tag cache-algebra
#[test]
fn test_conformance_suite_holds_revision_3_laws() {
    // The shipped backends, at revision 3: every check, revision 2's and
    // 3's among them, runs and passes.
    for (mode, report) in [
        (
            CacheMode::Composable,
            suite(&InProcessFactory(|store: &Path| composable(store))),
        ),
        (
            CacheMode::WholeWorkspace,
            suite(&InProcessFactory(|store: &Path| {
                StoreBackend::whole_workspace(store, Box::new(SyntheticBuilder))
            })),
        ),
    ] {
        assert!(report.passed(), "{mode}:\n{}", summary(&report));
        let expected = checks::expected(mode, SCHEMA_VERSION, true);
        assert_eq!(report.expected, expected);
        for law in checks::REVISION_3.into_iter().chain([checks::CONTRACT_PATHS]) {
            assert_eq!(
                report.outcome(law),
                Some(&CheckOutcome::Passed),
                "{mode}: {law}"
            );
        }
        assert_eq!(
            report.outcome(checks::CONTRACT_PATHS_CONTENT).is_some(),
            mode == CacheMode::Composable,
            "{mode}: the content of a cut is a composable law"
        );
    }

    // A backend that writes deliveries passes, and the suite saw a delivery
    // written and inspected (not the refusal branch).
    let requests: Requests = Rc::default();
    let report = suite(&RecordingFactory {
        inner: InProcessFactory(|store: &Path| {
            Ok::<_, ProtocolError>(DeliveringBackend {
                inner: composable(store)?,
                leaks_layout: false,
                roots: Roots::Workspace,
            })
        }),
        revision: None,
        requests: requests.clone(),
    });
    assert!(
        report.passed(),
        "the delivering backend:\n{}",
        summary(&report)
    );
    let deliveries: Vec<Value> = requests
        .borrow()
        .iter()
        .filter(|request| {
            request["operation"] == "export" && request["params"].get("delivery").is_some()
        })
        .map(|request| request["params"]["destination"].clone())
        .collect();
    assert_eq!(deliveries.len(), 1, "one delivery was asked for");
    let inspected_delivery = requests
        .borrow()
        .iter()
        .filter(|request| {
            request["operation"] == "inspect" && request["params"]["bundle"] == deliveries[0]
        })
        .count();
    assert_eq!(
        inspected_delivery, 2,
        "the delivery was read back, and refused under another digest"
    );

    // The same backend delivering every repository of the layout fails the
    // delivery law, and only it.
    let report = suite(&InProcessFactory(|store: &Path| {
        Ok::<_, ProtocolError>(DeliveringBackend {
            inner: composable(store)?,
            leaks_layout: true,
            roots: Roots::Workspace,
        })
    }));
    assert_eq!(
        failed(&report),
        BTreeSet::from([checks::EXPORT_DELIVERY]),
        "{}",
        summary(&report)
    );
    match report.outcome(checks::EXPORT_DELIVERY) {
        Some(CheckOutcome::Failed(reason)) => assert!(
            reason.contains("with the checkouts of") || reason.contains("holds content of"),
            "{reason}"
        ),
        other => panic!("{other:?}"),
    }
}

/// A delivery's roots are absolute and strictly sorted, by role and then
/// path. A delivery read as restoring into a workspace root and then a store
/// root passes. The same roots unsorted, a root named twice or a relative
/// root each fail `export-delivery-conforms` alone, which names the roots.
/// @tag nsp7
/// @tag cache-algebra
#[test]
fn test_conformance_suite_requires_sorted_absolute_delivery_roots() {
    let delivering = |roots: Roots| {
        suite(&InProcessFactory(move |store: &Path| {
            Ok::<_, ProtocolError>(DeliveringBackend {
                inner: composable(store)?,
                leaks_layout: false,
                roots,
            })
        }))
    };
    let report = delivering(Roots::WorkspaceAndStore);
    assert!(report.passed(), "{}", summary(&report));
    for roots in [
        Roots::StoreFirst,
        Roots::WorkspaceTwice,
        Roots::RelativeStore,
    ] {
        let report = delivering(roots);
        assert_eq!(
            failed(&report),
            BTreeSet::from([checks::EXPORT_DELIVERY]),
            "{roots:?}:\n{}",
            summary(&report)
        );
        match report.outcome(checks::EXPORT_DELIVERY) {
            Some(CheckOutcome::Failed(reason)) => {
                assert!(reason.contains("with the roots"), "{roots:?}: {reason}")
            }
            other => panic!("{roots:?}: {other:?}"),
        }
    }
}

/// A backend reporting revision 1 or 2 is held to the laws of its revision
/// and passes, and the suite never sends it what a later revision added
/// (`paths` to 1; `inspect` and `delivery` to 1 and 2). Vacuity guard: the
/// same backend reporting 3 is sent all three.
/// @tag nsp7
/// @tag cache-algebra
#[test]
fn test_conformance_suite_never_sends_later_revisions_to_older_backends() {
    for (revision, expected_later) in [
        (1, BTreeSet::new()),
        (2, BTreeSet::from(["paths"])),
        (3, BTreeSet::from(["paths", "inspect", "delivery"])),
    ] {
        let requests: Requests = Rc::default();
        let report = suite(&RecordingFactory {
            inner: InProcessFactory(|store: &Path| composable(store)),
            revision: Some(revision),
            requests: requests.clone(),
        });
        assert_eq!(
            report.backend.as_ref().map(|backend| backend.schema_version),
            Some(revision)
        );
        assert!(
            report.passed(),
            "revision {revision}:\n{}",
            summary(&report)
        );
        assert_eq!(
            report.expected,
            checks::expected(CacheMode::Composable, revision, true)
        );
        assert_eq!(
            later_revision_requests(&requests.borrow()),
            expected_later,
            "revision {revision}"
        );
    }
    // The revision decides the checks; the fixture decides the content of a
    // cut: without a path subset it is not expected.
    assert!(
        !checks::expected(CacheMode::Composable, 3, false)
            .contains(&checks::CONTRACT_PATHS_CONTENT)
    );
    assert_eq!(
        checks::expected(CacheMode::WholeWorkspace, 1, true),
        checks::for_mode(CacheMode::WholeWorkspace)
    );
}

/// Over a fixture that declares no path subset, a composable backend's cut
/// is held to the identity part of `paths` only, and still passes.
/// @tag nsp6
/// @tag cache-algebra
#[test]
fn test_conformance_fixture_without_a_path_subset_checks_the_cut_by_identity() {
    let dir = tempfile::tempdir().expect("dir");
    let mut fixture = ConformanceFixture::synthetic(&dir.path().join("fixture")).expect("fixture");
    fixture.path_subset = None;
    // The fixture file form: the optional fields may be left out.
    let mut text = serde_json::to_value(&fixture).unwrap();
    assert!(text.get("path_subset").is_none() && text.get("deliverable").is_none());
    text.as_object_mut().unwrap().remove("relocated_root");
    assert!(serde_json::from_value::<ConformanceFixture>(text).is_err());
    let report = run(
        &InProcessFactory(|store: &Path| composable(store)),
        &fixture,
        &dir.path().join("suite"),
    );
    assert!(report.passed(), "{}", summary(&report));
    assert_eq!(
        report.outcome(checks::CONTRACT_PATHS),
        Some(&CheckOutcome::Passed)
    );
    assert_eq!(report.outcome(checks::CONTRACT_PATHS_CONTENT), None);
}
