// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The conformance suite: the protocol contract every materializer is held to.
//!
//! `specs/Workspace-Repositories.md` §"Project materializer protocol": "A
//! conformance suite, runnable against any materializer executable, checks the
//! protocol contract (schemas, version refusal, purity of `plan`, refusals,
//! retry idempotence) so the two adapters and third-party materializers are
//! held to the same rules."
//!
//! [`run_conformance`] takes a descriptor (any executable) and a fixture that
//! says which source to resolve and what to select, and runs every check
//! through the real preparer ([`crate::preparer`]), so the suite exercises
//! exactly the code path production uses. Each check is reported on its own;
//! a failed check does not stop the others where they can still run. The
//! `ah-materializer-conformance` binary wraps it for the command line.

use crate::client::{CancelToken, Confinement, Isolation, ProjectMaterializerClient, interpret};
use crate::error::ProjectMaterializerError as Error;
use crate::invocation::InvocationKey;
use crate::preparer::{AuthorizedPlan, PreparerDirs, PreparerOptions, ProjectMaterializerPreparer};
use crate::protocol::{
    DescribeParams, ErrorCode, MaterializeParams, MaterializeResult, Operation,
    PATH_SELECTION_SCHEMA_VERSION, PathIsolation, PathSelection, Plan, PlanParams,
    ResolutionSnapshot, SourceSpec,
};
use crate::registry::ProjectMaterializerDescriptor;
use crate::schema::{self, Definition};
use crate::validate::DestinationError;
use crate::verify::{compare_result, inspect_layout};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// The checks, in the order they run.
pub mod checks {
    /// `describe` answers per the schema, speaks version 1, runs here, and
    /// accepts the descriptor's configuration.
    pub const DESCRIBE: &str = "describe-conforms";
    /// A request in an unknown protocol version is refused with the typed
    /// `unsupported-protocol-version` error.
    pub const VERSION_REFUSAL: &str = "unknown-protocol-version-refused";
    /// `resolve` writes nothing outside the preparer-owned cache, and returns a
    /// content-addressed snapshot.
    pub const RESOLVE_CACHE_ONLY: &str = "resolve-writes-only-to-cache";
    /// Resolving the same source twice pins the same snapshot.
    pub const RESOLVE_REPEATABLE: &str = "resolve-is-repeatable";
    /// `plan` succeeds with no network and a read-only filesystem, writing
    /// nothing.
    pub const PLAN_PURE: &str = "plan-is-pure";
    /// The same snapshot and selection plan identically.
    pub const PLAN_DETERMINISTIC: &str = "plan-is-deterministic";
    /// The plan passes the preparer's checks and is the expected closure.
    pub const PLAN_AUTHORIZED: &str = "plan-passes-shared-checks";
    /// An unknown project is refused with `unknown-project`.
    pub const UNKNOWN_PROJECT: &str = "unknown-project-refused";
    /// An existing non-empty destination is refused before invocation.
    pub const DESTINATION_REFUSED: &str = "non-empty-destination-refused";
    /// `materialize` produces exactly the authorized plan, which is published.
    pub const MATERIALIZE_MATCHES: &str = "materialize-matches-plan";
    /// A retry with the same key is idempotent: after a preparer restart it
    /// returns the published result without invoking, and a re-invocation
    /// produces the same layout.
    pub const RETRY_IDEMPOTENT: &str = "retry-is-idempotent";
    /// A killed `materialize` publishes nothing, and a retry with its key
    /// after a restart succeeds.
    pub const KILLED_PUBLISHES_NOTHING: &str = "killed-materialize-publishes-nothing";
    /// Path-prefix selections (schema version 2): a materializer that reports
    /// schema version 2 or later plans a prefix of a materialized
    /// repository focus-only with the closure unchanged, and refuses a prefix
    /// the repository lacks with `unknown-path`; for one that reports schema
    /// version 1 the preparer refuses a path selection with
    /// `UnsupportedSchemaVersion` naming the version, and the materializer
    /// itself refuses one sent to it directly.
    pub const PATH_PREFIX_PLAN: &str = "path-prefix-plan";

    /// Every check.
    pub const ALL: [&str; 13] = [
        DESCRIBE,
        VERSION_REFUSAL,
        RESOLVE_CACHE_ONLY,
        RESOLVE_REPEATABLE,
        PLAN_PURE,
        PLAN_DETERMINISTIC,
        PLAN_AUTHORIZED,
        UNKNOWN_PROJECT,
        DESTINATION_REFUSED,
        MATERIALIZE_MATCHES,
        RETRY_IDEMPOTENT,
        KILLED_PUBLISHES_NOTHING,
        PATH_PREFIX_PLAN,
    ];
}

/// What the suite runs against.
#[derive(Clone, Debug)]
pub struct ConformanceFixture {
    /// The workspace source to resolve.
    pub source: SourceSpec,
    /// The projects to select.
    pub projects: Vec<String>,
    /// An optional repository subset.
    pub repositories: Option<Vec<String>>,
    /// A project the source does not define.
    pub unknown_project: String,
    /// The closure the plan must have: repository ID to pinned commit. Empty
    /// to skip the comparison.
    pub expected_closure: BTreeMap<String, String>,
    /// Trees `resolve` must not change (the source checkout, its remotes,
    /// the home directory). The suite fingerprints them before and after.
    pub watched_roots: Vec<PathBuf>,
    /// An empty directory the suite owns: preparer state, cache and
    /// destinations go here.
    pub work_dir: PathBuf,
    /// A directory of a closure repository for `path-prefix-plan`:
    /// `(repository, prefix)`. `None`: the suite takes the first directory of
    /// the first closure repository that has one, from the layout
    /// `materialize` published.
    pub path_prefix: Option<(String, String)>,
}

/// How the suite runs.
#[derive(Clone, Copy, Debug)]
pub struct ConformanceOptions {
    /// The isolation `describe` and `plan` run under. Anything but
    /// [`Isolation::Sandbox`] fails `plan-is-pure` (purity is verified only in
    /// the sandbox); `Unconfined` exists so the other checks can still be run
    /// where no sandbox is available.
    pub isolation: Isolation,
}

impl Default for ConformanceOptions {
    fn default() -> Self {
        Self {
            isolation: crate::client::default_isolation(),
        }
    }
}

/// One check's outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    /// It passed.
    Passed,
    /// It failed, with the reason.
    Failed(String),
    /// It could not run, because something it depends on failed.
    NotRun(String),
}

/// One check of the report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    /// The check's name (see [`checks`]).
    pub name: &'static str,
    /// Its outcome.
    pub outcome: CheckOutcome,
}

/// The suite's report.
#[derive(Clone, Debug, Default)]
pub struct ConformanceReport {
    /// Every check, in order.
    pub checks: Vec<CheckResult>,
}

impl ConformanceReport {
    /// Whether every check passed.
    pub fn passed(&self) -> bool {
        self.checks.len() == checks::ALL.len()
            && self.checks.iter().all(|check| check.outcome == CheckOutcome::Passed)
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

    fn skip(&mut self, name: &'static str, reason: &str) {
        self.checks.push(CheckResult {
            name,
            outcome: CheckOutcome::NotRun(reason.to_string()),
        });
    }
}

impl fmt::Display for ConformanceReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for check in &self.checks {
            match &check.outcome {
                CheckOutcome::Passed => writeln!(f, "PASS    {}", check.name)?,
                CheckOutcome::Failed(reason) => writeln!(f, "FAIL    {}: {reason}", check.name)?,
                CheckOutcome::NotRun(reason) => writeln!(f, "NOT RUN {}: {reason}", check.name)?,
            }
        }
        let failed = self.not_passed().len();
        if failed == 0 {
            write!(f, "all {} checks passed", self.checks.len())
        } else {
            write!(f, "{failed} of {} checks did not pass", self.checks.len())
        }
    }
}

/// Run the suite against `descriptor`.
pub async fn run_conformance(
    descriptor: &ProjectMaterializerDescriptor,
    fixture: &ConformanceFixture,
    options: ConformanceOptions,
) -> ConformanceReport {
    let mut report = ConformanceReport::default();
    let client = match ProjectMaterializerClient::new(descriptor.clone()) {
        Ok(client) => client,
        Err(error) => {
            for name in checks::ALL {
                report.skip(name, &format!("the descriptor cannot be used: {error}"));
            }
            return report;
        }
    };
    let dirs = PreparerDirs {
        cache_dir: fixture.work_dir.join("cache"),
        state_dir: fixture.work_dir.join("state"),
    };
    let preparer_options = PreparerOptions {
        isolation: options.isolation,
        fall_back_to_unconfined: false,
        // The suite checks the protocol contract, and its filesystem diff
        // must see what `resolve` and `materialize` would do on their own:
        // confined, a write outside the cache fails before it can be seen.
        // Confinement is the preparer's policy, held by its own end-to-end
        // test (`e2e_wa5_materializer_fetches_are_confined`).
        fetch_isolation: Isolation::Unconfined,
        ..PreparerOptions::default()
    };
    // A fresh preparer over the same directories is a restarted preparer.
    let preparer =
        || ProjectMaterializerPreparer::new(client.clone(), dirs.clone(), preparer_options.clone());

    report.record(
        checks::DESCRIBE,
        preparer().describe().await.map(|_| ()).map_err(|e| e.to_string()),
    );
    report.record(
        checks::VERSION_REFUSAL,
        version_refusal(&client, fixture, options).await,
    );

    // resolve. The preparer itself records the snapshot it resolved under its
    // state directory (for pure previews); that is the preparer's write, not
    // the materializer's, so it is excluded with the cache.
    let exclusions = [dirs.cache_dir.clone(), dirs.state_dir.join("snapshots")];
    // The preparer's state directory exists wherever a preparer runs; only
    // its snapshot record is written by `resolve`.
    if let Err(error) = std::fs::create_dir_all(&dirs.state_dir) {
        report.record(
            checks::RESOLVE_CACHE_ONLY,
            Err(format!(
                "cannot create the preparer state directory: {error}"
            )),
        );
    }
    let before = fingerprint_all(&fixture.watched_roots, &exclusions);
    let snapshot = preparer().resolve(&fixture.source).await;
    let after = fingerprint_all(&fixture.watched_roots, &exclusions);
    let snapshot = match snapshot {
        Ok(snapshot) => {
            report.record(
                checks::RESOLVE_CACHE_ONLY,
                compare_fingerprints(&before, &after),
            );
            snapshot
        }
        Err(error) => {
            report.record(
                checks::RESOLVE_CACHE_ONLY,
                Err(format!("resolve failed: {error}")),
            );
            for name in &checks::ALL[3..] {
                report.skip(name, "resolve failed");
            }
            return report;
        }
    };
    report.record(
        checks::RESOLVE_REPEATABLE,
        match preparer().resolve(&fixture.source).await {
            Ok(again) if again.id == snapshot.id => Ok(()),
            Ok(again) => Err(format!(
                "a second resolve pinned {}, the first {}",
                again.id, snapshot.id
            )),
            Err(error) => Err(format!("a second resolve failed: {error}")),
        },
    );

    // plan
    let repositories = fixture.repositories.as_deref();
    let pure_plan = preparer().plan(&snapshot, &fixture.projects, repositories).await;
    let plan = match pure_plan {
        // Purity is established only by the sandbox: unconfined, a write
        // outside the scratch directory or a network call goes unnoticed.
        Ok(planned) if planned.isolation == Isolation::Sandbox => {
            report.record(checks::PLAN_PURE, Ok(()));
            Some(planned.plan)
        }
        Ok(planned) => {
            report.record(
                checks::PLAN_PURE,
                Err(format!(
                    "plan ran {}; purity is verified only in the sandbox",
                    planned.isolation.as_str()
                )),
            );
            Some(planned.plan)
        }
        Err(error) => {
            report.record(checks::PLAN_PURE, Err(error.to_string()));
            // The remaining checks judge other properties; give them a plan
            // made without the purity constraint, so one broken property
            // fails one check.
            unconfined_plan(&client, &snapshot, fixture).await
        }
    };
    let Some(plan) = plan else {
        for name in &checks::ALL[5..] {
            report.skip(name, "no plan could be obtained");
        }
        return report;
    };
    report.record(
        checks::PLAN_DETERMINISTIC,
        match preparer().plan(&snapshot, &fixture.projects, repositories).await {
            Ok(again) if again.plan == plan => Ok(()),
            Ok(_) => Err("a second plan of the same snapshot and selection differs".to_string()),
            Err(_) => match unconfined_plan(&client, &snapshot, fixture).await {
                Some(again) if again == plan => Ok(()),
                Some(_) => {
                    Err("a second plan of the same snapshot and selection differs".to_string())
                }
                None => Err("a second plan failed".to_string()),
            },
        },
    );

    let destination = fixture.work_dir.join("destinations").join("published");
    let authorized = preparer().authorize(
        &plan,
        &snapshot,
        &fixture.projects,
        repositories,
        None,
        &destination,
    );
    report.record(
        checks::PLAN_AUTHORIZED,
        match &authorized {
            Err(error) => Err(error.to_string()),
            Ok(_) => expected_closure(&plan, &fixture.expected_closure),
        },
    );
    let pure = report.outcome(checks::PLAN_PURE) == Some(&CheckOutcome::Passed);
    report.record(
        checks::UNKNOWN_PROJECT,
        unknown_project(&preparer(), &snapshot, fixture, pure).await,
    );
    report.record(
        checks::DESTINATION_REFUSED,
        non_empty_destination(&preparer(), &plan, &snapshot, fixture).await,
    );

    let Ok(authorized) = authorized else {
        for name in &checks::ALL[9..] {
            report.skip(name, "the plan was not authorized");
        }
        return report;
    };
    let key = InvocationKey::new("conformance-publish").expect("valid key");
    let published = preparer().materialize(&authorized, &key, None).await;
    report.record(
        checks::MATERIALIZE_MATCHES,
        match &published {
            Ok(done) if done.invoked && done.destination.is_dir() => Ok(()),
            Ok(_) => Err("the first materialization did not invoke the materializer".to_string()),
            Err(error) => Err(error.to_string()),
        },
    );
    report.record(
        checks::RETRY_IDEMPOTENT,
        match &published {
            Ok(done) => {
                retry_idempotent(
                    &preparer(),
                    &client,
                    &authorized,
                    &key,
                    &done.result,
                    fixture,
                )
                .await
            }
            Err(_) => Err("nothing was published to retry".to_string()),
        },
    );
    report.record(
        checks::KILLED_PUBLISHES_NOTHING,
        killed_materialize(&preparer, &plan, &snapshot, fixture).await,
    );
    report.record(
        checks::PATH_PREFIX_PLAN,
        path_prefix_plan(&preparer(), &snapshot, fixture, &plan, &destination, pure).await,
    );
    report
}

/// The first directory (by name, `.git` excluded) of the first repository
/// of `plan` that has one, as materialized under `destination`. The suite
/// learns a real prefix from the layout `materialize` published, so it needs
/// nothing materializer-specific from the fixture.
fn first_directory(plan: &Plan, destination: &Path) -> Option<(String, String)> {
    for repo in &plan.repositories {
        let mut names: Vec<String> = std::fs::read_dir(destination.join(&repo.path))
            .ok()?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != ".git")
            .collect();
        names.sort();
        if let Some(name) = names.into_iter().next() {
            return Some((repo.id.clone(), name));
        }
    }
    None
}

/// Plan `paths` for the fixture's selection. Purity is `plan-is-pure`'s to
/// judge: a materializer that failed that check is asked as a plain process
/// in a throwaway directory (after the preparer's schema-version check), so
/// that one broken property fails one check. The preparer checks that the
/// plan answers the request; the unconfined route leaves that to the caller.
async fn plan_paths(
    preparer: &ProjectMaterializerPreparer,
    snapshot: &ResolutionSnapshot,
    fixture: &ConformanceFixture,
    paths: &PathSelection,
    pure: bool,
) -> Result<Plan, Error> {
    if pure {
        return preparer
            .plan_with_paths(
                snapshot,
                &fixture.projects,
                fixture.repositories.as_deref(),
                Some(paths),
            )
            .await
            .map(|planned| planned.plan);
    }
    let described = preparer.describe().await?.result;
    if described.schema_version() < PATH_SELECTION_SCHEMA_VERSION {
        // The refusal happens before any invocation, so the sandbox does
        // not matter.
        return preparer
            .plan_with_paths(
                snapshot,
                &fixture.projects,
                fixture.repositories.as_deref(),
                Some(paths),
            )
            .await
            .map(|planned| planned.plan);
    }
    plan_paths_directly(preparer, snapshot, fixture, paths).await
}

/// Send `plan` with `paths` straight to the materializer, as a plain process
/// in a throwaway directory, past the preparer's schema-version check.
async fn plan_paths_directly(
    preparer: &ProjectMaterializerPreparer,
    snapshot: &ResolutionSnapshot,
    fixture: &ConformanceFixture,
    paths: &PathSelection,
) -> Result<Plan, Error> {
    let cwd = fresh_dir(&fixture.work_dir, "path-prefix-plan")
        .map_err(|e| Error::io("cannot create", &fixture.work_dir, e))?;
    let params = PlanParams {
        snapshot: snapshot.clone(),
        projects: fixture.projects.clone(),
        repositories: fixture.repositories.clone(),
        paths: Some(paths.clone()),
    };
    preparer
        .client()
        .invoke::<_, Plan>(Operation::Plan, &params, &Confinement::Direct { cwd }, None)
        .await
        .map(|invoked| invoked.result)
}

async fn path_prefix_plan(
    preparer: &ProjectMaterializerPreparer,
    snapshot: &ResolutionSnapshot,
    fixture: &ConformanceFixture,
    plan: &Plan,
    destination: &Path,
    pure: bool,
) -> Result<(), String> {
    let described = preparer.describe().await.map_err(|e| e.to_string())?.result;
    let chosen = fixture.path_prefix.clone().or_else(|| first_directory(plan, destination));
    let Some((repository, prefix)) = (match chosen {
        Some(chosen) => Some(chosen),
        // A materializer below schema version 2 is never sent the selection:
        // the preparer refuses before invoking it, so any prefix of a closure
        // repository exercises that refusal, whether or not the repository
        // has directories.
        None if described.schema_version() < PATH_SELECTION_SCHEMA_VERSION => plan
            .repositories
            .first()
            .map(|repo| (repo.id.clone(), "ah-conformance-prefix".to_string())),
        None => None,
    }) else {
        return Err(format!(
            "no repository of the materialized closure under {} has a directory to select",
            destination.display()
        ));
    };
    let selection = |prefix: &str| PathSelection {
        repository: repository.clone(),
        prefixes: vec![prefix.to_string()],
    };
    let planned = plan_paths(preparer, snapshot, fixture, &selection(&prefix), pure).await;
    if described.schema_version() < PATH_SELECTION_SCHEMA_VERSION {
        // A materializer that predates path-prefix selections: the preparer
        // refuses to send it one, naming the version it reports ...
        match planned {
            Err(Error::UnsupportedSchemaVersion { reported, .. })
                if reported == described.schema_version() => {}
            other => {
                return Err(format!(
                    "a path selection was not refused for a materializer reporting schema \
                     version {}: {other:?}",
                    described.schema_version()
                ));
            }
        }
        // ... and the materializer itself refuses one sent past that check,
        // so a caller that skips the preparer never gets a plan that ignores
        // the selection (it would hold the whole repository, unfocused).
        return match plan_paths_directly(preparer, snapshot, fixture, &selection(&prefix)).await {
            Err(Error::Refused { .. }) => Ok(()),
            other => Err(format!(
                "a materializer reporting schema version {} did not refuse a path selection \
                 sent to it directly: {other:?}",
                described.schema_version()
            )),
        };
    }
    let planned =
        planned.map_err(|e| format!("planning prefix {prefix:?} of {repository}: {e}"))?;
    let answered = planned.path_selection.as_ref().ok_or("the plan reports no path_selection")?;
    if answered.isolation != PathIsolation::FocusOnly
        || answered.repository != repository
        || answered.prefixes != vec![prefix.clone()]
    {
        return Err(format!(
            "the path selection does not answer {repository}:{prefix} focus-only: {answered:?}"
        ));
    }
    let ids = |plan: &Plan| plan.repositories.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    if ids(&planned) != ids(plan) {
        return Err(format!(
            "a path selection changed the closure from {:?} to {:?}",
            ids(plan),
            ids(&planned)
        ));
    }
    let missing = format!("{prefix}/ah-conformance-no-such-directory");
    match plan_paths(preparer, snapshot, fixture, &selection(&missing), pure).await {
        Err(Error::Refused { error, .. }) if error.code == ErrorCode::UnknownPath => Ok(()),
        other => Err(format!(
            "a prefix the repository lacks ({missing}) was not refused with unknown-path: {other:?}"
        )),
    }
}

async fn version_refusal(
    client: &ProjectMaterializerClient,
    fixture: &ConformanceFixture,
    options: ConformanceOptions,
) -> Result<(), String> {
    let mut request = client.request(Operation::Describe, &DescribeParams {});
    request["protocol_version"] = Value::from(2);
    let scratch = fresh_dir(&fixture.work_dir, "version-scratch")?;
    let raw = client
        .invoke_raw(
            Operation::Describe,
            &request,
            &Confinement::Pure {
                scratch,
                isolation: options.isolation,
            },
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
    let document: Value = serde_json::from_slice(&raw.stdout)
        .map_err(|e| format!("the refusal is not one JSON document: {e}"))?;
    schema::validate(Definition::ErrorResponse, &document)
        .map_err(|errors| format!("the refusal violates the schema: {}", errors.join("; ")))?;
    let code = document["error"]["code"].as_str().unwrap_or_default();
    if code != ErrorCode::UnsupportedProtocolVersion.as_str() {
        return Err(format!("the refusal's code is {code:?}"));
    }
    if !document["error"]["supported_versions"]
        .as_array()
        .is_some_and(|versions| versions.contains(&Value::from(1)))
    {
        return Err("the refusal does not list version 1 as supported".to_string());
    }
    match interpret::<Value>(Operation::Describe, &raw) {
        Err(Error::UnsupportedProtocolVersion { .. }) => Ok(()),
        other => Err(format!(
            "the client did not surface the typed error: {other:?}"
        )),
    }
}

/// A plan made as a plain process in a throwaway directory, ignoring purity.
async fn unconfined_plan(
    client: &ProjectMaterializerClient,
    snapshot: &ResolutionSnapshot,
    fixture: &ConformanceFixture,
) -> Option<Plan> {
    let cwd = fresh_dir(&fixture.work_dir, "impure-plan").ok()?;
    let params = PlanParams {
        snapshot: snapshot.clone(),
        projects: fixture.projects.clone(),
        repositories: fixture.repositories.clone(),
        paths: None,
    };
    client
        .invoke::<_, Plan>(Operation::Plan, &params, &Confinement::Direct { cwd }, None)
        .await
        .ok()
        .map(|invoked| invoked.result)
}

fn expected_closure(plan: &Plan, expected: &BTreeMap<String, String>) -> Result<(), String> {
    if expected.is_empty() {
        return Ok(());
    }
    let actual: BTreeMap<String, String> = plan
        .repositories
        .iter()
        .map(|repo| (repo.id.clone(), repo.commit.clone()))
        .collect();
    if &actual == expected {
        Ok(())
    } else {
        Err(format!("the closure is {actual:?}, expected {expected:?}"))
    }
}

async fn unknown_project(
    preparer: &ProjectMaterializerPreparer,
    snapshot: &ResolutionSnapshot,
    fixture: &ConformanceFixture,
    pure: bool,
) -> Result<(), String> {
    let projects = std::slice::from_ref(&fixture.unknown_project);
    // Purity is `plan-is-pure`'s to judge; here only the refusal counts, so a
    // materializer that failed that check is asked without the sandbox.
    let mut outcome = Err(Error::Unsupported("not run".to_string()));
    if pure {
        outcome = preparer.plan(snapshot, projects, None).await.map(|planned| planned.plan);
    }
    if !pure
        || matches!(
            outcome,
            Err(Error::NotPure { .. }) | Err(Error::Sandbox { .. })
        )
    {
        let cwd = fresh_dir(&fixture.work_dir, "unknown-project")?;
        let params = PlanParams {
            snapshot: snapshot.clone(),
            projects: projects.to_vec(),
            repositories: None,
            paths: None,
        };
        outcome = preparer
            .client()
            .invoke::<_, Plan>(Operation::Plan, &params, &Confinement::Direct { cwd }, None)
            .await
            .map(|invoked| invoked.result);
    }
    match outcome {
        Err(Error::Refused { error, .. }) if error.code == ErrorCode::UnknownProject => Ok(()),
        Err(Error::Refused { error, .. }) => {
            Err(format!("refused with {}, not unknown-project", error.code))
        }
        Err(other) => Err(format!("failed without the typed refusal: {other}")),
        Ok(_) => Err(format!("project {} was planned", fixture.unknown_project)),
    }
}

async fn non_empty_destination(
    preparer: &ProjectMaterializerPreparer,
    plan: &Plan,
    snapshot: &ResolutionSnapshot,
    fixture: &ConformanceFixture,
) -> Result<(), String> {
    let destination = fixture.work_dir.join("destinations").join("occupied");
    // Authorized while empty, then occupied: the refusal must come from the
    // check made right before invocation, not only from authorization.
    std::fs::create_dir_all(&destination).map_err(|e| e.to_string())?;
    let authorized = preparer
        .authorize(
            plan,
            snapshot,
            &fixture.projects,
            fixture.repositories.as_deref(),
            None,
            &destination,
        )
        .map_err(|e| format!("authorizing an empty destination failed: {e}"))?;
    std::fs::write(destination.join("keep.txt"), "not yours").map_err(|e| e.to_string())?;
    let parent = destination.parent().expect("has a parent").to_path_buf();
    let siblings_before = list(&parent);
    let key = InvocationKey::new("conformance-occupied").expect("valid key");
    let outcome = preparer.materialize(&authorized, &key, None).await;
    let untouched = std::fs::read_to_string(destination.join("keep.txt")).ok().as_deref()
        == Some("not yours")
        && list(&destination) == vec!["keep.txt".to_string()]
        && list(&parent) == siblings_before;
    match outcome {
        Err(Error::Destination(DestinationError::NotEmpty(_))) if untouched => Ok(()),
        Err(Error::Destination(DestinationError::NotEmpty(_))) => {
            Err("refused, but the destination or its directory changed".to_string())
        }
        other => Err(format!(
            "materialize into a non-empty destination: {other:?}"
        )),
    }
}

async fn retry_idempotent(
    preparer: &ProjectMaterializerPreparer,
    client: &ProjectMaterializerClient,
    authorized: &AuthorizedPlan,
    key: &InvocationKey,
    first: &MaterializeResult,
    fixture: &ConformanceFixture,
) -> Result<(), String> {
    let before = fingerprint(authorized.destination(), &[]);
    let retried = preparer
        .materialize(authorized, key, None)
        .await
        .map_err(|e| format!("the retry after a restart failed: {e}"))?;
    if retried.invoked {
        return Err("the retry invoked the materializer again".to_string());
    }
    if &retried.result != first {
        return Err("the retry returned another result".to_string());
    }
    if fingerprint(authorized.destination(), &[]) != before {
        return Err("the retry changed the published destination".to_string());
    }
    // The materializer itself: the same key into a fresh directory, twice,
    // yields the same layout.
    let mut layouts = Vec::new();
    for attempt in 0..2 {
        let staging = fresh_dir(&fixture.work_dir, &format!("reinvoke-{attempt}"))?;
        let params = MaterializeParams {
            plan: authorized.plan().clone(),
            destination: staging.display().to_string(),
            invocation_key: key.as_str().to_string(),
        };
        let invoked = client
            .invoke::<_, MaterializeResult>(
                Operation::Materialize,
                &params,
                &Confinement::Direct {
                    cwd: staging.clone(),
                },
                None,
            )
            .await
            .map_err(|e| format!("re-invocation {attempt} failed: {e}"))?;
        let mut mismatches = compare_result(authorized.plan(), &invoked.result);
        mismatches.extend(inspect_layout(&staging, authorized.plan(), &invoked.result));
        if !mismatches.is_empty() {
            return Err(format!(
                "re-invocation {attempt}: {}",
                mismatches.join("; ")
            ));
        }
        layouts.push(invoked.result.repositories);
    }
    if layouts[0] != layouts[1] || layouts[0] != first.repositories {
        return Err("re-invocations with the same key produced different layouts".to_string());
    }
    Ok(())
}

async fn killed_materialize(
    preparer: &dyn Fn() -> ProjectMaterializerPreparer,
    plan: &Plan,
    snapshot: &ResolutionSnapshot,
    fixture: &ConformanceFixture,
) -> Result<(), String> {
    let destination = fixture.work_dir.join("destinations").join("killed");
    let parent = destination.parent().expect("has a parent").to_path_buf();
    std::fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
    let authorized = preparer()
        .authorize(
            plan,
            snapshot,
            &fixture.projects,
            fixture.repositories.as_deref(),
            None,
            &destination,
        )
        .map_err(|e| e.to_string())?;
    let key = InvocationKey::new("conformance-killed").expect("valid key");
    // Killed as soon as it is running: deterministic, whatever it got to.
    let cancel = CancelToken::kill_on_spawn();
    let outcome = preparer().materialize(&authorized, &key, Some(&cancel)).await;
    match outcome {
        Err(Error::Cancelled { .. }) => {}
        other => return Err(format!("the killed materialization ended with {other:?}")),
    }
    if destination.exists() {
        return Err("the killed materialization published its destination".to_string());
    }
    let leftovers: Vec<String> = list(&parent)
        .into_iter()
        .filter(|name| name.contains("killed.ah-materialize-"))
        .collect();
    if !leftovers.is_empty() {
        return Err(format!(
            "staging directories were left behind: {leftovers:?}"
        ));
    }
    // A restarted preparer completes the same key.
    let retried = preparer()
        .materialize(&authorized, &key, None)
        .await
        .map_err(|e| format!("the retry after the kill failed: {e}"))?;
    if !retried.invoked || !destination.is_dir() {
        return Err("the retry after the kill did not materialize".to_string());
    }
    Ok(())
}

fn fresh_dir(work_dir: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = work_dir.join("scratch").join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| format!("cannot clear {}: {e}", dir.display()))?;
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

fn list(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// The fingerprint of one filesystem entry: kind, permissions, size, and the
/// content digest of a file or the target of a symlink.
pub type Fingerprint = BTreeMap<PathBuf, String>;

/// Fingerprint every entry under `root` (not following symlinks), skipping
/// `exclusions` and everything below them. Modification times are left out on
/// purpose: a write that restores identical bytes is not a change of content,
/// and every real change alters a digest, a size or the set of entries.
pub fn fingerprint(root: &Path, exclusions: &[PathBuf]) -> Fingerprint {
    let mut out = BTreeMap::new();
    fingerprint_into(root, exclusions, &mut out);
    out
}

fn fingerprint_all(roots: &[PathBuf], exclusions: &[PathBuf]) -> Fingerprint {
    let mut out = BTreeMap::new();
    for root in roots {
        fingerprint_into(root, exclusions, &mut out);
    }
    out
}

fn fingerprint_into(path: &Path, exclusions: &[PathBuf], out: &mut Fingerprint) {
    if exclusions.iter().any(|excluded| path.starts_with(excluded)) {
        return;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        out.insert(path.to_path_buf(), "absent".to_string());
        return;
    };
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode()
    };
    #[cfg(not(unix))]
    let mode = u32::from(meta.permissions().readonly());
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).map(|t| t.display().to_string()).unwrap_or_default();
        out.insert(path.to_path_buf(), format!("symlink {target}"));
    } else if meta.is_dir() {
        out.insert(path.to_path_buf(), format!("dir {mode:o}"));
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.filter_map(|entry| entry.ok()) {
                fingerprint_into(&entry.path(), exclusions, out);
            }
        }
    } else {
        let digest = std::fs::read(path)
            .map(|bytes| hex::encode(Sha256::digest(bytes)))
            .unwrap_or_else(|e| format!("unreadable {e}"));
        out.insert(
            path.to_path_buf(),
            format!("file {mode:o} {} {digest}", meta.len()),
        );
    }
}

/// The paths whose fingerprints differ, or `Ok` when none do.
pub fn compare_fingerprints(before: &Fingerprint, after: &Fingerprint) -> Result<(), String> {
    let mut changed: Vec<String> = Vec::new();
    for (path, value) in before {
        match after.get(path) {
            None => changed.push(format!("removed {}", path.display())),
            Some(other) if other != value => changed.push(format!("changed {}", path.display())),
            Some(_) => {}
        }
    }
    for path in after.keys() {
        if !before.contains_key(path) {
            changed.push(format!("created {}", path.display()));
        }
    }
    if changed.is_empty() {
        Ok(())
    } else {
        changed.truncate(20);
        Err(format!(
            "wrote outside the preparer cache: {}",
            changed.join(", ")
        ))
    }
}
