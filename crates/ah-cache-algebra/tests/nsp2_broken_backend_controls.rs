// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP2, NSP6 and NSP7: the conformance suite rejects backends that break a
//! law the standing faults ([`ah_cache_algebra::reference::Fault`]) leave
//! alone, each naming that law, accepts the conforming answers it documents,
//! and its command line reports the verdict by its exit status
//! (`specs/Named-Starting-Points.md` § "Cache algebra" → "Laws" and
//! "Conformance suite").
//!
//! # Mocks
//!
//! - `allowed_mocks`: `Bent`, the shipped composable reference backend with
//!   one rule of one operation changed (its `import`, `produce`, `export`,
//!   `contract` or `inspect`), and `BentEnvelope`, a transport over it that
//!   changes one envelope rule (the protocol version it reads, the message
//!   of an `unknown-operation` refusal). Justification: each check of the
//!   suite must be shown to fail a backend that breaks exactly its law, and
//!   the standing faults break seven laws only; the in-process transport
//!   applies the envelope rules itself, so no backend behind it can break
//!   them.
//!   Every other operation of every test backend is the shipped backend's,
//!   so each one fails exactly one law, which the tests assert.
//!
//! Everything else is real: stores, bundles and fixtures on the real
//! filesystem, the wire form for every request, and the conformance and
//! reference backend executables Cargo built for these tests.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::client::Transport;
use ah_cache_algebra::conformance::{
    BackendFactory, CheckOutcome, ConformanceFixture, ConformanceReport, InProcessFactory, checks,
    run,
};
use ah_cache_algebra::digest::{bytes_address, file_address};
use ah_cache_algebra::protocol::*;
use ah_cache_algebra::reference::{StoreBackend, SyntheticBuilder};
use ah_process_output::ReliableOutput;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The one rule a [`Bent`] backend changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    /// `import` answers every artifact without its parents.
    ImportDropsParents,
    /// `produce` reports the parents of an artifact over several
    /// repositories in reverse order, not sorted by identity.
    ProduceReversesParents,
    /// `export` appends a bundle of every artifact of the store to the
    /// bundle of the requested ones, and `import` and `inspect` read past
    /// it: the bundle carries what was not asked for, the imported store
    /// does not.
    ExportPadsTheBundle,
    /// `contract` with `paths` and `excluded` (of another repository than
    /// the one cut) ignores the `paths`.
    ExcludingIgnoresPaths,
    /// `inspect` reports another tenant than the bundle's.
    InspectMisnamesTheTenant,
    /// `export` with `delivery` is refused with `invalid-request`, writing
    /// nothing: a conforming answer for a layout that is not deliverable.
    DeliveryIsAnInvalidRequest,
}

/// The shipped composable reference backend with one [`Rule`] changed.
struct Bent {
    inner: StoreBackend,
    rule: Rule,
}

/// How [`Rule::ExportPadsTheBundle`] marks its bundles.
const PADDED_MAGIC: &[u8] = b"AH-TEST-PADDED-BUNDLE 1\n";

fn refusal(code: ErrorCode, message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(code, message)
}

impl Bent {
    fn opened(store: &Path, rule: Rule) -> Result<Self, ProtocolError> {
        Ok(Self {
            inner: StoreBackend::composable(store, Box::new(SyntheticBuilder))?,
            rule,
        })
    }

    /// [`Rule::ExportPadsTheBundle`]'s `export`: the reference bundle of the
    /// requested artifacts, then the reference bundle of every artifact of
    /// the store.
    fn padded_export(&self, params: ExportParams) -> Result<ExportResult, ProtocolError> {
        let store = self.inner.store();
        let scratch = store.scratch()?;
        let requested = scratch.path().join("requested.bundle");
        let exported = self.inner.export(ExportParams {
            artifacts: params.artifacts.clone(),
            destination: requested.display().to_string(),
            delivery: None,
        })?;
        let everything = scratch.path().join("everything.bundle");
        self.inner.export(ExportParams {
            artifacts: store.artifact_identities()?,
            destination: everything.display().to_string(),
            delivery: None,
        })?;
        let read = |path: &Path| {
            std::fs::read(path).map_err(|error| refusal(ErrorCode::Internal, error.to_string()))
        };
        let inner = read(&requested)?;
        let mut bytes = PADDED_MAGIC.to_vec();
        bytes.extend(format!("{}\n", inner.len()).as_bytes());
        bytes.extend(&inner);
        bytes.extend(read(&everything)?);
        let destination = Path::new(&params.destination);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|error| refusal(ErrorCode::InvalidRequest, error.to_string()))?;
        Ok(ExportResult {
            bundle: params.destination.clone(),
            digest: file_address(destination)
                .map_err(|error| refusal(ErrorCode::Internal, error.to_string()))?,
            artifacts: exported.artifacts,
        })
    }

    /// The requested artifacts' reference bundle out of a padded bundle,
    /// written to a scratch directory of the store (removed when the
    /// returned directory is dropped), and its digest. The padded bundle is
    /// checked against `digest` first, so a tampered one is refused as the
    /// reference backend refuses it.
    fn unpadded(
        &self,
        bundle: &str,
        digest: &str,
    ) -> Result<(tempfile::TempDir, PathBuf, String), ProtocolError> {
        let invalid = |message: &str| refusal(ErrorCode::BundleInvalid, message);
        let bytes = std::fs::read(bundle).map_err(|error| invalid(&error.to_string()))?;
        if bytes_address(&bytes) != digest {
            return Err(invalid("the bundle does not have the digest it was given"));
        }
        let rest = bytes.strip_prefix(PADDED_MAGIC).ok_or_else(|| invalid("not padded"))?;
        let newline = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or_else(|| invalid("no length"))?;
        let length: usize = std::str::from_utf8(&rest[..newline])
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| invalid("the length is not a number"))?;
        let inner = (newline + 1)
            .checked_add(length)
            .and_then(|end| rest.get(newline + 1..end))
            .ok_or_else(|| invalid("the bundle is shorter than its length"))?;
        let scratch = self.inner.store().scratch()?;
        let path = scratch.path().join("requested.bundle");
        std::fs::write(&path, inner)
            .map_err(|error| refusal(ErrorCode::Internal, error.to_string()))?;
        Ok((scratch, path, bytes_address(inner)))
    }
}

impl CacheBackend for Bent {
    fn describe(&self) -> Result<BackendDescription, ProtocolError> {
        self.inner.describe()
    }

    fn produce(&self, params: ProduceParams) -> Result<Artifact, ProtocolError> {
        let mut artifact = self.inner.produce(params)?;
        if self.rule == Rule::ProduceReversesParents {
            artifact.parents.reverse();
        }
        Ok(artifact)
    }

    fn combine(&self, params: CombineParams) -> Result<Artifact, ProtocolError> {
        self.inner.combine(params)
    }

    fn compatible(&self, params: CompatibleParams) -> Result<Compatibility, ProtocolError> {
        self.inner.compatible(params)
    }

    fn contract(&self, mut params: ContractParams) -> Result<ContractOutcome, ProtocolError> {
        let cut_and_excluded = params
            .paths
            .as_ref()
            .is_some_and(|paths| !params.excluded.contains(&paths.repository))
            && !params.excluded.is_empty();
        if self.rule == Rule::ExcludingIgnoresPaths && cut_and_excluded {
            params.paths = None;
        }
        self.inner.contract(params)
    }

    fn export(&self, params: ExportParams) -> Result<ExportResult, ProtocolError> {
        match self.rule {
            Rule::DeliveryIsAnInvalidRequest if params.delivery.is_some() => Err(refusal(
                ErrorCode::InvalidRequest,
                "the layout is not one this backend delivers",
            )),
            Rule::ExportPadsTheBundle if params.delivery.is_none() => self.padded_export(params),
            _ => self.inner.export(params),
        }
    }

    fn import(&self, params: ImportParams) -> Result<ImportResult, ProtocolError> {
        let mut result = if self.rule == Rule::ExportPadsTheBundle {
            let (_scratch, path, digest) = self.unpadded(&params.bundle, &params.digest)?;
            self.inner.import(ImportParams {
                bundle: path.display().to_string(),
                digest,
            })?
        } else {
            self.inner.import(params)?
        };
        if self.rule == Rule::ImportDropsParents {
            for artifact in &mut result.artifacts {
                artifact.parents.clear();
            }
        }
        Ok(result)
    }

    fn inspect(&self, params: InspectParams) -> Result<BundleManifest, ProtocolError> {
        let mut manifest = if self.rule == Rule::ExportPadsTheBundle {
            let (_scratch, path, digest) = self.unpadded(&params.bundle, &params.digest)?;
            self.inner.inspect(InspectParams {
                bundle: path.display().to_string(),
                digest,
            })?
        } else {
            self.inner.inspect(params)?
        };
        if self.rule == Rule::InspectMisnamesTheTenant {
            manifest.tenant = format!("not-{}", manifest.tenant);
        }
        Ok(manifest)
    }
}

/// The one envelope rule a [`BentEnvelope`] transport changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvelopeRule {
    /// A request in any protocol version is answered as one in version 1.
    IgnoresTheProtocolVersion,
    /// The `unknown-operation` refusal names the protocol version but not
    /// the operation.
    RefusalOmitsTheOperation,
}

/// The transport of an in-process backend with one [`EnvelopeRule`]
/// changed.
struct BentEnvelope {
    inner: Box<dyn Transport>,
    rule: EnvelopeRule,
}

impl Transport for BentEnvelope {
    fn exchange(&self, request: &Value) -> Result<Value, String> {
        match self.rule {
            EnvelopeRule::IgnoresTheProtocolVersion => {
                let mut request = request.clone();
                request["protocol_version"] = json!(PROTOCOL_VERSION);
                self.inner.exchange(&request)
            }
            EnvelopeRule::RefusalOmitsTheOperation => {
                let mut response = self.inner.exchange(request)?;
                if response["error"]["code"] == "unknown-operation" {
                    response["error"]["message"] = json!(format!(
                        "not an operation of cache backend protocol version {PROTOCOL_VERSION}"
                    ));
                }
                Ok(response)
            }
        }
    }
}

/// Backends of `inner` behind a [`BentEnvelope`].
struct BentEnvelopeFactory<F> {
    inner: F,
    rule: EnvelopeRule,
}

impl<F: BackendFactory> BackendFactory for BentEnvelopeFactory<F> {
    fn open(&self, store: &Path) -> Result<Box<dyn Transport>, String> {
        Ok(Box::new(BentEnvelope {
            inner: self.inner.open(store)?,
            rule: self.rule,
        }))
    }
}

fn composable(store: &Path) -> Result<StoreBackend, ProtocolError> {
    StoreBackend::composable(store, Box::new(SyntheticBuilder))
}

/// The suite over the synthetic fixture, changed by `adjust`.
fn suite_with(
    factory: &dyn BackendFactory,
    adjust: impl FnOnce(&mut ConformanceFixture),
) -> ConformanceReport {
    let dir = tempfile::tempdir().expect("dir");
    let mut fixture = ConformanceFixture::synthetic(&dir.path().join("fixture")).expect("fixture");
    adjust(&mut fixture);
    run(factory, &fixture, &dir.path().join("suite"))
}

fn suite(factory: &dyn BackendFactory) -> ConformanceReport {
    suite_with(factory, |_| {})
}

fn bent(rule: Rule) -> ConformanceReport {
    suite(&InProcessFactory(move |store: &Path| {
        Bent::opened(store, rule)
    }))
}

fn summary(report: &ConformanceReport) -> String {
    report
        .checks
        .iter()
        .map(|check| format!("{}: {:?}", check.name, check.outcome))
        .collect::<Vec<_>>()
        .join("\n")
}

fn with_outcome(
    report: &ConformanceReport,
    wanted: fn(&CheckOutcome) -> bool,
) -> BTreeSet<&'static str> {
    report
        .checks
        .iter()
        .filter(|check| wanted(&check.outcome))
        .map(|check| check.name)
        .collect()
}

fn failed(report: &ConformanceReport) -> BTreeSet<&'static str> {
    with_outcome(report, |outcome| matches!(outcome, CheckOutcome::Failed(_)))
}

fn not_run(report: &ConformanceReport) -> BTreeSet<&'static str> {
    with_outcome(report, |outcome| matches!(outcome, CheckOutcome::NotRun(_)))
}

/// Assert that `report` failed exactly `laws`, each with a reason, ran
/// every other check, and so did not pass.
fn assert_fails_only(report: &ConformanceReport, laws: &[&'static str]) {
    assert!(!report.passed(), "passed:\n{}", summary(report));
    assert_eq!(
        failed(report),
        laws.iter().copied().collect::<BTreeSet<_>>(),
        "other laws than {laws:?} failed:\n{}",
        summary(report)
    );
    assert_eq!(
        not_run(report),
        BTreeSet::new(),
        "checks did not run:\n{}",
        summary(report)
    );
    for law in laws {
        assert!(
            matches!(report.outcome(law), Some(CheckOutcome::Failed(reason)) if !reason.is_empty()),
            "{law} is not failed with a reason"
        );
    }
}

/// The reason `law` failed with in `report`.
fn reason(report: &ConformanceReport, law: &str) -> String {
    match report.outcome(law) {
        Some(CheckOutcome::Failed(reason)) => reason.clone(),
        other => panic!("{law} is {other:?}:\n{}", summary(report)),
    }
}

/// A backend whose `import` answers a combined artifact without its parents
/// reuses that artifact's identity for another set of parents: the suite
/// fails `identity-not-reused` alone, naming the identity and the field.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_suite_rejects_an_import_that_drops_parents() {
    let report = bent(Rule::ImportDropsParents);
    assert_fails_only(&report, &[checks::IDENTITY_NOT_REUSED]);
    let reason = reason(&report, checks::IDENTITY_NOT_REUSED);
    assert!(
        reason.contains("came back with another parents"),
        "{reason}"
    );
}

/// A backend whose `produce` over several repositories reports the same
/// identity and content digest as the combination of the per-repository
/// productions, but other parents (unsorted), fails
/// `produce-equals-combined-productions` alone.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_suite_rejects_a_produce_with_other_parents_than_its_combination() {
    let report = bent(Rule::ProduceReversesParents);
    assert_fails_only(&report, &[checks::PRODUCE_EQUALS_COMBINED]);
}

/// A bundle that carries the bytes of artifacts nobody asked for breaks
/// `export-holds-exactly-the-requested` even when the backend's `import`
/// leaves them out of its store: the suite scans the bundle file too, and
/// reports the two content scans that need such an export as not run.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_suite_rejects_a_bundle_that_carries_unrequested_content() {
    let report = bent(Rule::ExportPadsTheBundle);
    assert!(!report.passed(), "passed:\n{}", summary(&report));
    assert_eq!(
        failed(&report),
        BTreeSet::from([checks::EXPORT_EXACT]),
        "{}",
        summary(&report)
    );
    assert_eq!(
        not_run(&report),
        BTreeSet::from([
            checks::CONTRACT_EQUALS_PRODUCE,
            checks::CONTRACT_PATHS_CONTENT
        ]),
        "{}",
        summary(&report)
    );
    let reason = reason(&report, checks::EXPORT_EXACT);
    assert!(reason.contains("arrived with an artifact"), "{reason}");
}

/// A composable `contract` that cuts a repository to `paths` only while
/// nothing is excluded answers the uncut repository when another one is
/// excluded too: the suite fails `contract-paths-conforms` (and the content
/// of the cut) for it.
/// @tag nsp6
/// @tag cache-algebra
#[test]
fn test_suite_rejects_a_cut_that_is_dropped_with_an_exclusion() {
    let report = bent(Rule::ExcludingIgnoresPaths);
    assert_fails_only(
        &report,
        &[checks::CONTRACT_PATHS, checks::CONTRACT_PATHS_CONTENT],
    );
    let reason = reason(&report, checks::CONTRACT_PATHS);
    assert!(reason.contains("the uncut"), "{reason}");
}

/// An `inspect` that reports another tenant than the bundle's fails
/// `inspect-reports-the-bundle` alone.
/// @tag nsp7
/// @tag cache-algebra
#[test]
fn test_suite_rejects_an_inspect_that_misreports_the_bundle() {
    let report = bent(Rule::InspectMisnamesTheTenant);
    assert_fails_only(&report, &[checks::INSPECT_REPORTS]);
}

/// `invalid-request` is a conforming answer to a delivery over a layout the
/// fixture does not declare deliverable, and no answer to one over a layout
/// it does: the same backend passes the first suite and fails
/// `export-delivery-conforms` alone in the second.
/// @tag nsp7
/// @tag cache-algebra
#[test]
fn test_suite_accepts_invalid_request_only_for_a_layout_that_is_not_deliverable() {
    let factory =
        InProcessFactory(|store: &Path| Bent::opened(store, Rule::DeliveryIsAnInvalidRequest));
    let report = suite(&factory);
    assert!(report.passed(), "{}", summary(&report));
    let report = suite_with(&factory, |fixture| fixture.deliverable = true);
    assert_fails_only(&report, &[checks::EXPORT_DELIVERY]);
    let reason = reason(&report, checks::EXPORT_DELIVERY);
    assert!(reason.contains("invalid-request"), "{reason}");
}

/// A backend that answers a request in protocol version 0 or 2 as if it
/// were in version 1 fails `unknown-protocol-version-refused` alone.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_suite_rejects_a_backend_that_ignores_the_protocol_version() {
    let report = suite(&BentEnvelopeFactory {
        inner: InProcessFactory(|store: &Path| composable(store)),
        rule: EnvelopeRule::IgnoresTheProtocolVersion,
    });
    assert_fails_only(&report, &[checks::VERSION_REFUSAL]);
}

/// An `unknown-operation` refusal must name the operation as well as the
/// protocol version: one that names the version only fails
/// `unknown-operation-refused` alone.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_suite_rejects_an_unknown_operation_refusal_without_the_operation() {
    let report = suite(&BentEnvelopeFactory {
        inner: InProcessFactory(|store: &Path| composable(store)),
        rule: EnvelopeRule::RefusalOmitsTheOperation,
    });
    assert_fails_only(&report, &[checks::UNKNOWN_OPERATION]);
}

/// The suite tampers with a bundle whatever its last byte. The reference
/// backend passes over a fixture whose bundles end in a byte with its lowest
/// bit set, which the tampered copy must still change. Vacuity guard: the
/// bundle of the first repository's artifact does end in such a byte.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_suite_tampers_with_a_bundle_whatever_its_last_byte() {
    let dir = tempfile::tempdir().expect("dir");
    let fixture = ConformanceFixture::synthetic(&dir.path().join("fixture")).expect("fixture");
    for root in [&fixture.workspace_root, &fixture.relocated_root] {
        for repository in fixture.repositories.values() {
            // The last file of a repository's outputs, by path.
            let file = root.join(&repository.path).join("src/lib.txt");
            let mut text = std::fs::read_to_string(&file).expect("source");
            text.push('!');
            std::fs::write(&file, text).expect("source");
        }
    }
    // Vacuity guard: the bundle of one repository's artifact ends in `!`.
    let backend = composable(&dir.path().join("probe")).expect("backend");
    let (id, repository) = fixture.repositories.iter().next().expect("a repository");
    let artifact = backend
        .produce(ProduceParams {
            tenant: fixture.tenant.clone(),
            members: BTreeMap::from([(
                id.clone(),
                Member {
                    revision: repository.revision.clone(),
                    path: repository.path.clone(),
                },
            )]),
            configuration: fixture.configuration.clone(),
            toolchain: fixture.toolchain.clone(),
            workspace_root: fixture.workspace_root.display().to_string(),
        })
        .expect("produce");
    let bundle = dir.path().join("probe.bundle");
    backend
        .export(ExportParams {
            artifacts: vec![artifact.identity],
            destination: bundle.display().to_string(),
            delivery: None,
        })
        .expect("export");
    let last = *std::fs::read(&bundle).expect("bundle").last().expect("a byte");
    assert_eq!(last, b'!', "the bundle ends in the fixture's last byte");
    assert_eq!(last & 1, 1, "and its lowest bit is set");

    let report = run(
        &InProcessFactory(|store: &Path| composable(store)),
        &fixture,
        &dir.path().join("suite"),
    );
    assert!(report.passed(), "{}", summary(&report));
}

/// A fixture whose path subset is malformed (a directory inside another, a
/// directory outside the repository, a single directory) is reported, by
/// both checks of `paths` that use it, as the fixture's fault.
/// @tag nsp6
/// @tag cache-algebra
#[test]
fn test_suite_reports_a_malformed_path_subset_of_the_fixture() {
    let cases: [(&str, &[&str]); 3] = [
        ("a directory inside another", &["packages", "packages/one"]),
        (
            "a directory outside the repository",
            &["../escape", "packages/one"],
        ),
        ("a single directory", &["packages/one"]),
    ];
    for (case, directories) in cases {
        let report = suite_with(
            &InProcessFactory(|store: &Path| composable(store)),
            |fixture| {
                let subset = fixture.path_subset.as_mut().expect("a path subset");
                let marker = subset.directories.values().next().cloned().expect("a marker");
                subset.directories =
                    directories.iter().map(|dir| (dir.to_string(), marker.clone())).collect();
            },
        );
        assert_eq!(
            failed(&report),
            BTreeSet::from([checks::CONTRACT_PATHS, checks::CONTRACT_PATHS_CONTENT]),
            "{case}:\n{}",
            summary(&report)
        );
        for law in [checks::CONTRACT_PATHS, checks::CONTRACT_PATHS_CONTENT] {
            let reason = reason(&report, law);
            assert!(
                reason.contains("the fixture's path subset"),
                "{case}: {law}: {reason}"
            );
        }
    }
}

/// `ah-cache-conformance` runs the suite against a backend process and
/// reports the verdict by its exit status. For the reference backend it
/// prints a header naming the backend and its mode, then a `PASS` line per
/// check the backend is held to, and exits 0. A suite that cannot pass exits
/// 1: over a fixture file with too few repositories it prints the failed
/// check and the checks not run, and against a backend that cannot start it
/// prints a JSON report that has no backend. A usage error exits 2.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_conformance_command_reports_the_verdict_by_its_exit_status() {
    let conformance = env!("CARGO_BIN_EXE_ah-cache-conformance");
    let backend = env!("CARGO_BIN_EXE_ah-cache-reference-backend");
    let dir = tempfile::tempdir().expect("dir");
    let command = |args: &[&str]| -> (Option<i32>, String, String) {
        let output = Command::new(conformance)
            .args(args)
            .reliable_output()
            .expect("ah-cache-conformance runs");
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let work = |name: &str| dir.path().join(name).display().to_string();
    let reference = [backend, "--store", "{store}", "--mode", "composable"];

    let (code, stdout, stderr) = command(
        &[
            &["--work-dir", &work("conforming"), "--"][..],
            &reference[..],
        ]
        .concat(),
    );
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    let mut lines = stdout.lines();
    let header = lines.next().unwrap_or_default();
    assert!(
        header.starts_with("backend ah-composable-reference ") && header.ends_with(" (composable)"),
        "{header:?}"
    );
    let passed: BTreeSet<String> = lines.map(str::to_string).collect();
    let expected: BTreeSet<String> = checks::expected(CacheMode::Composable, SCHEMA_VERSION, true)
        .into_iter()
        .map(|check| format!("PASS {check}"))
        .collect();
    assert_eq!(passed, expected, "{stdout}");

    // A fixture file the suite cannot run over: two repositories.
    let mut fixture = ConformanceFixture::synthetic(&dir.path().join("fixture")).expect("fixture");
    fixture.repositories.pop_last();
    let fixture_file = dir.path().join("fixture.json");
    std::fs::write(&fixture_file, serde_json::to_vec(&fixture).expect("JSON")).expect("fixture");
    let fixture_file = fixture_file.display().to_string();
    let (code, stdout, stderr) = command(
        &[
            &["--fixture", &fixture_file, "--work-dir", &work("two"), "--"][..],
            &reference[..],
        ]
        .concat(),
    );
    assert_eq!(code, Some(1), "{stdout}\n{stderr}");
    let mut expected =
        vec!["FAIL describe-conforms: the fixture needs at least three repositories".to_string()];
    expected.extend(
        checks::COMMON[1..]
            .iter()
            .map(|check| format!("NOT RUN {check}: the fixture is unusable")),
    );
    assert_eq!(stdout.lines().collect::<Vec<_>>(), expected, "{stdout}");

    // A backend that cannot start: describe fails, so the report names no
    // backend.
    let (code, stdout, stderr) = command(
        &[
            &["--json", "--work-dir", &work("dead"), "--"][..],
            &reference[..],
            &["--fault", "no-such-fault"][..],
        ]
        .concat(),
    );
    assert_eq!(code, Some(1), "{stdout}\n{stderr}");
    let report: Value = serde_json::from_str(&stdout).expect("a JSON report");
    assert_eq!(report["backend"], Value::Null, "{report}");
    let outcomes: Vec<(&str, &str)> = report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .map(|check| {
            (
                check["name"].as_str().unwrap_or_default(),
                check["outcome"]["outcome"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    let mut expected = vec![(checks::DESCRIBE, "failed")];
    expected.extend(checks::COMMON[1..].iter().map(|check| (*check, "not-run")));
    assert_eq!(outcomes, expected, "{report}");

    // Usage errors: no backend, a fixture that is not there.
    let (code, _, stderr) = command(&[]);
    assert_eq!(code, Some(2), "{stderr}");
    let missing = dir.path().join("missing-fixture.json").display().to_string();
    let (code, _, stderr) = command(
        &[
            &["--fixture", &missing, "--work-dir", &work("missing"), "--"][..],
            &reference[..],
        ]
        .concat(),
    );
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("missing-fixture.json"), "{stderr}");
}
