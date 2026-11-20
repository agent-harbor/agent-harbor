// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP1 end-to-end: named starting-point definitions resolved through the
//! plain Git materializer (`specs/Named-Starting-Points.md` § "Definition";
//! `specs/Workspace-Repositories.md` § "Project materializer protocol" →
//! "Path-prefix selections").
//!
//! Everything is real: the workspace is a multi-repository Git fixture with
//! local bare `file://` remotes (`ah_repo::test_helpers::multi_repo`), the
//! materializer is this crate's `ah-git-materializer` executable (and, as the
//! pre-extension negative control, `ah-materializer-fixture` reporting schema
//! version 1), every operation goes through the production preparer, `plan`
//! runs in the Linux session sandbox, and tracked refs are read with
//! `git ls-remote`.
//!
//! # Mocks
//!
//! None. `ah-materializer-fixture --fault old-schema-version` is the plain Git
//! adapter that reports the schema version materializers had before
//! path-prefix selections: it is the negative control of the version check,
//! not a stand-in for a boundary.
//!
//! The session sandbox is Linux-only, so the file is too.

#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::PathBuf;

use ah_named_starting_points::stale::{StampStore, tracked_heads};
use ah_named_starting_points::{
    Freshness, GitLsRemote, NamedStartingPointResolution, PreparationStamp, ResolveError,
    StaleReason, StartingPointDefinition, parse_definition, resolve_definition,
};
use ah_project_materializer::conformance::{
    CheckOutcome, ConformanceFixture, ConformanceOptions, checks, run_conformance,
};
use ah_project_materializer::protocol::{
    ErrorCode, PROTOCOL_VERSION, PathSelection, ResolutionSnapshot, SourceSpec,
};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    Isolation, PreparerDirs, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerError,
    ProjectMaterializerPreparer, capability,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use serde_json::{Value, json};

const MEMBERSHIP: &str = ".agents/projects.toml";
const WORKSPACE: &str = "ws_01JC0000000000000000000000";
const TENANT: &str = "org-nsp1";

/// A per-test log under the target directory, named on failure only.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("nsp1");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(std::io::stderr(), "test log: {}", self.path.display());
        }
    }
}

/// The workspace: `app` depends on `lib`; project `web` holds `app`, project
/// `tools` holds `tool`, project `monos` holds the monorepo `mono`, whose
/// tree has `services/api`, `libs/core` and `docs`. Every member's remote
/// branch is `main`, which is also its tracked branch.
struct Workspace {
    fixture: WorkspaceFixture,
    work: tempfile::TempDir,
    dirs: PreparerDirs,
}

fn workspace(log: &mut TestLog) -> Workspace {
    assert!(ah_repo::test_helpers::git_available(), "git is required");
    let fixture = WorkspaceFixture::builder()
        .member("app")
        .member("lib")
        .member("tool")
        .member("mono")
        .project("web", &["app"])
        .project("tools", &["tool"])
        .project("monos", &["mono"])
        .depends_on("app", "lib")
        .build()
        .expect("fixture");
    for name in ["app", "lib", "tool"] {
        fixture
            .commit_and_push(name, &[("src/main.txt", &format!("{name} v2\n"))], "second")
            .expect("commit");
    }
    fixture
        .commit_and_push(
            "mono",
            &[
                ("services/api/main.rs", "fn main() {}\n"),
                ("libs/core/lib.rs", "pub fn core() {}\n"),
                ("docs/readme.md", "docs\n"),
            ],
            "monorepo layout",
        )
        .expect("monorepo commit");
    fixture.commit_membership(MEMBERSHIP).expect("membership");
    let home = fixture.base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    // SAFETY: nextest runs each test in its own process; set before any thread
    // that reads the environment is started.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("GIT_CONFIG_GLOBAL", fixture.git_config());
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    }
    let work = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("work dir");
    let dirs = PreparerDirs {
        cache_dir: work.path().join("cache"),
        state_dir: work.path().join("state"),
    };
    log.line(format!(
        "fixture at {}, work at {}",
        fixture.base.display(),
        work.path().display()
    ));
    Workspace {
        fixture,
        work,
        dirs,
    }
}

fn descriptor(id: &str, argv: Vec<String>) -> ProjectMaterializerDescriptor {
    ProjectMaterializerDescriptor {
        id: id.to_string(),
        argv,
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: vec![
            capability::NETWORK_FETCH.to_string(),
            capability::CREDENTIALS_REPOSITORY.to_string(),
        ],
        origin: DescriptorOrigin::Builtin,
    }
}

fn git_adapter() -> ProjectMaterializerDescriptor {
    descriptor(
        "plain-git",
        vec![env!("CARGO_BIN_EXE_ah-git-materializer").to_string()],
    )
}

/// The plain Git adapter reporting schema version 1, as a materializer that
/// predates path-prefix selections does.
fn pre_extension_adapter() -> ProjectMaterializerDescriptor {
    descriptor(
        "plain-git",
        vec![
            env!("CARGO_BIN_EXE_ah-materializer-fixture").to_string(),
            "--fault".to_string(),
            "old-schema-version".to_string(),
        ],
    )
}

/// A preparer whose pure operations are sandboxed (never unconfined) and
/// whose fetches run unconfined, as the interactive `ah workspace
/// materialize` runs them; their confinement has its own test
/// (`wa5_confined_fetch_e2e.rs`).
fn preparer(
    descriptor: ProjectMaterializerDescriptor,
    dirs: &PreparerDirs,
) -> ProjectMaterializerPreparer {
    ProjectMaterializerPreparer::new(
        ProjectMaterializerClient::new(descriptor).expect("client"),
        dirs.clone(),
        PreparerOptions {
            isolation: Isolation::Sandbox,
            fall_back_to_unconfined: false,
            fetch_isolation: Isolation::Unconfined,
            ..PreparerOptions::default()
        },
    )
}

async fn snapshot(ws: &Workspace) -> ResolutionSnapshot {
    preparer(git_adapter(), &ws.dirs)
        .resolve(&SourceSpec {
            repository: ws.fixture.root.display().to_string(),
            revision: "HEAD".to_string(),
        })
        .await
        .expect("resolve the workspace")
}

fn known() -> BTreeSet<String> {
    BTreeSet::from(["plain-git".to_string()])
}

fn definition(name: &str, table: Value) -> StartingPointDefinition {
    parse_definition(name, &table, &known())
        .unwrap_or_else(|refusals| panic!("definition {name}: {refusals:?}"))
}

fn repositories(ids: &[&str]) -> Value {
    json!({ "source": { "workspace": WORKSPACE, "repositories": ids } })
}

async fn resolve(
    ws: &Workspace,
    definition: &StartingPointDefinition,
    snapshot: &ResolutionSnapshot,
    log: &mut TestLog,
) -> Result<NamedStartingPointResolution, ResolveError> {
    let resolved = resolve_definition(
        definition,
        &preparer(git_adapter(), &ws.dirs),
        snapshot,
        TENANT,
    )
    .await;
    log.line(format!("resolve {}: {resolved:?}", definition.name));
    resolved
}

fn head(ws: &Workspace, member: &str) -> String {
    let path = ws.fixture.member(member).expect("member");
    ws.fixture.git(&path, &["rev-parse", "HEAD"]).expect("rev-parse")
}

/// A definition's selection, materializer version and recipe reach the WA3
/// descriptor it resolves to; two definitions that differ only in their name
/// resolve to the same descriptor.
/// @tag nsp1
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp1_definition_inputs_reach_the_descriptor() {
    let mut log = TestLog::new("e2e_nsp1_definition_inputs_reach_the_descriptor");
    let ws = workspace(&mut log);
    let snapshot = snapshot(&ws).await;
    let body = json!({
        "source": { "workspace": WORKSPACE, "repositories": ["app"] },
        "materializer": "plain-git",
        "recipe": {
            "commands": [["make", "all"], ["make", "check"]],
            "environment": { "CC": "clang" },
            "toolchain": { "rustc": "1.94.1" }
        },
        "cache": { "mode": "composable" }
    });
    let web = definition("web", body.clone());
    let renamed = definition("web-renamed", body.clone());
    let mut wider_body = body.clone();
    wider_body["source"]["repositories"] = json!(["app", "tool"]);
    let wider = definition("web", wider_body);

    let a = resolve(&ws, &web, &snapshot, &mut log).await.expect("resolve web");
    let b = resolve(&ws, &renamed, &snapshot, &mut log).await.expect("resolve renamed");
    let c = resolve(&ws, &wider, &snapshot, &mut log).await.expect("resolve wider");
    let described = preparer(git_adapter(), &ws.dirs).describe().await.expect("describe");

    let inputs = &a.descriptor.inputs;
    // Vacuity guard: a commit map entry for every selected repository (and
    // its dependency), at the commit its remote's `main` points at.
    for id in &a.selected {
        assert_eq!(
            inputs.commit_map.get(id).map(|repo| repo.commit.clone()),
            Some(head(&ws, id)),
            "selected repository {id} in the commit map: {inputs:?}"
        );
    }
    assert_eq!(a.selected, vec!["app".to_string()]);
    assert_eq!(inputs.closure, vec!["app".to_string(), "lib".to_string()]);
    assert_eq!(inputs.commit_map["lib"].commit, head(&ws, "lib"));
    assert_eq!(inputs.source.workspace, WORKSPACE);
    assert_eq!(inputs.source.commit, snapshot.source.commit);
    assert_eq!(a.descriptor.tenant, TENANT);
    // The materializer and its version, as `describe` reports them.
    assert_eq!(inputs.materializer.id, "plain-git");
    assert_eq!(inputs.materializer.version, described.result.version);
    assert!(!inputs.materializer.version.is_empty());
    // The recipe and the toolchain.
    assert_eq!(
        inputs.recipe.commands,
        vec![
            vec!["make".to_string(), "all".to_string()],
            vec!["make".to_string(), "check".to_string()]
        ]
    );
    assert_eq!(inputs.recipe.environment["CC"], "clang");
    assert_eq!(inputs.platform.toolchain["rustc"], "1.94.1");
    assert_eq!(a.focus, None);

    // Two definitions that differ only in their name: the same descriptor.
    assert_eq!(a.descriptor, b.descriptor);
    assert_eq!(a.cache_key, b.cache_key);
    assert_eq!(a.definition_digest, b.definition_digest);

    // Negative control: one more repository changes the descriptor.
    assert_ne!(c.descriptor, a.descriptor);
    assert_ne!(c.cache_key, a.cache_key);
    assert!(c.descriptor.inputs.closure.contains(&"tool".to_string()));
}

/// A definition naming a plain-Git project resolves to the same repository
/// set as the equivalent explicit selection; renaming the project in the
/// membership file changes what it resolves to without editing it; an
/// undefined name is refused with the available names.
/// @tag nsp1
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp1_external_subset_resolves_by_name() {
    let mut log = TestLog::new("e2e_nsp1_external_subset_resolves_by_name");
    let ws = workspace(&mut log);
    let first = snapshot(&ws).await;
    let by_name = definition(
        "web",
        json!({ "source": { "workspace": WORKSPACE, "subset": "web" } }),
    );
    let explicit = definition("web", repositories(&["app"]));
    let named = resolve(&ws, &by_name, &first, &mut log).await.expect("by name");
    let listed = resolve(&ws, &explicit, &first, &mut log).await.expect("explicit");
    assert!(
        !named.descriptor.inputs.closure.is_empty(),
        "vacuity: a closure"
    );
    assert_eq!(named.selected, listed.selected);
    assert_eq!(
        named.descriptor.inputs.closure,
        listed.descriptor.inputs.closure
    );
    assert_eq!(
        named.descriptor.inputs.commit_map,
        listed.descriptor.inputs.commit_map
    );
    assert_eq!(
        named.descriptor, listed.descriptor,
        "the same repositories, the same descriptor"
    );

    // Rename the projects in the membership file: `web` becomes `web-old`
    // and `tools` takes the name `web`.
    let text = ws
        .fixture
        .membership_toml()
        .expect("membership")
        .replace("[projects.web]", "[projects.web-old]")
        .replace("[projects.tools]", "[projects.web]");
    ws.fixture
        .commit_files(
            &ws.fixture.root,
            &[(MEMBERSHIP, text.as_str())],
            "rename projects",
        )
        .expect("commit the renamed membership");
    let second = snapshot(&ws).await;
    assert_ne!(second.source.commit, first.source.commit);
    let renamed = resolve(&ws, &by_name, &second, &mut log).await.expect("after rename");
    assert_eq!(
        renamed.descriptor.inputs.closure,
        vec!["tool".to_string()],
        "the unchanged definition now resolves to what the file names web"
    );
    assert_eq!(
        renamed.definition_digest, named.definition_digest,
        "the definition is unchanged"
    );

    // Negative control: a name the file does not define, with the names it does.
    let missing = definition(
        "nothing",
        json!({ "source": { "workspace": WORKSPACE, "subset": "mobile" } }),
    );
    match resolve(&ws, &missing, &second, &mut log).await {
        Err(ResolveError::UnknownSubset { name, available }) => {
            assert_eq!(name, "mobile");
            for expected in ["monos", "web", "web-old"] {
                assert!(available.contains(&expected.to_string()), "{available:?}");
            }
            let message = ResolveError::UnknownSubset { name, available }.to_string();
            assert!(message.contains("web-old"), "{message}");
        }
        other => panic!("an undefined subset must be refused with the available names: {other:?}"),
    }
}

/// The extended `plan` returns the closure for a path-prefix selection of a
/// real monorepo, focus-only; a pre-extension materializer is refused naming
/// its schema version; the conformance suite carries the extension's case;
/// a prefix the repository lacks is refused.
/// @tag nsp1
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp1_path_prefix_plan_and_conformance() {
    let mut log = TestLog::new("e2e_nsp1_path_prefix_plan_and_conformance");
    let ws = workspace(&mut log);
    let snapshot = snapshot(&ws).await;

    let api = definition(
        "api",
        json!({ "source": { "workspace": WORKSPACE, "paths": {
            "repository": "mono", "prefixes": ["services/api", "libs/core/"]
        } } }),
    );
    let resolved = resolve(&ws, &api, &snapshot, &mut log).await.expect("resolve paths");
    let focus = resolved.focus.clone().expect("a path selection reports its focus");
    assert_eq!(focus.repository, "mono");
    assert_eq!(
        focus.prefixes,
        vec!["libs/core".to_string(), "services/api".to_string()]
    );
    assert_eq!(focus.isolation, "focus-only", "NSP-AREQ11: never enforced");
    assert_eq!(resolved.descriptor.inputs.closure, vec!["mono".to_string()]);
    assert_eq!(
        resolved.descriptor.inputs.commit_map["mono"].commit,
        head(&ws, "mono")
    );
    // The focus is not part of the descriptor: the whole repository is
    // prepared either way.
    let whole = resolve(
        &ws,
        &definition("mono", repositories(&["mono"])),
        &snapshot,
        &mut log,
    )
    .await
    .expect("resolve the whole monorepo");
    assert_eq!(resolved.descriptor, whole.descriptor);

    // The plan itself, through the preparer, in the sandbox.
    let planned = preparer(git_adapter(), &ws.dirs)
        .plan_with_paths(
            &snapshot,
            &["monos".to_string()],
            Some(&["mono".to_string()]),
            Some(&PathSelection {
                repository: "mono".to_string(),
                prefixes: vec!["services/api".to_string()],
            }),
        )
        .await
        .expect("plan a path selection");
    assert_eq!(
        planned.isolation,
        Isolation::Sandbox,
        "plan ran in the sandbox"
    );
    let selection = planned.plan.path_selection.clone().expect("path_selection");
    assert_eq!(selection.repository, "mono");
    assert_eq!(selection.isolation.as_str(), "focus-only");

    // Negative control: a prefix that does not exist in the repository.
    let missing = preparer(git_adapter(), &ws.dirs)
        .plan_with_paths(
            &snapshot,
            &["monos".to_string()],
            Some(&["mono".to_string()]),
            Some(&PathSelection {
                repository: "mono".to_string(),
                prefixes: vec!["services/no-such-service".to_string()],
            }),
        )
        .await;
    log.line(format!("missing prefix: {missing:?}"));
    match missing {
        Err(ProjectMaterializerError::Refused { error, .. }) => {
            assert_eq!(error.code, ErrorCode::UnknownPath, "{error}");
            assert!(
                error.message.contains("services/no-such-service"),
                "{error}"
            );
        }
        other => panic!("a missing prefix must be refused with unknown-path: {other:?}"),
    }
    let definition_missing = definition(
        "missing",
        json!({ "source": { "workspace": WORKSPACE, "paths": {
            "repository": "mono", "prefixes": ["services/no-such-service"]
        } } }),
    );
    assert!(resolve(&ws, &definition_missing, &snapshot, &mut log).await.is_err());

    // A materializer that predates the extension is refused, naming the
    // version it reports.
    let old = preparer(pre_extension_adapter(), &ws.dirs)
        .plan_with_paths(
            &snapshot,
            &["monos".to_string()],
            Some(&["mono".to_string()]),
            Some(&PathSelection {
                repository: "mono".to_string(),
                prefixes: vec!["services/api".to_string()],
            }),
        )
        .await;
    log.line(format!("pre-extension: {old:?}"));
    match old {
        Err(error @ ProjectMaterializerError::UnsupportedSchemaVersion { .. }) => {
            let message = error.to_string();
            assert!(message.contains("schema version 1"), "{message}");
            assert!(message.contains('2'), "{message}");
        }
        other => panic!("a pre-extension materializer must be refused: {other:?}"),
    }
    // Vacuity guard for that refusal: the same materializer plans without
    // a path selection.
    preparer(pre_extension_adapter(), &ws.dirs)
        .plan(&snapshot, &["monos".to_string()], None)
        .await
        .expect("the pre-extension materializer plans a repository selection");

    // The conformance suite carries the extension's case, for both kinds of
    // materializer.
    for (label, adapter) in [
        ("plain-git", git_adapter()),
        ("pre-extension", pre_extension_adapter()),
    ] {
        let work = ws.work.path().join(format!("conformance-{label}"));
        std::fs::create_dir_all(&work).expect("work");
        let fixture = ConformanceFixture {
            source: SourceSpec {
                repository: ws.fixture.root.display().to_string(),
                revision: "HEAD".to_string(),
            },
            projects: vec!["monos".to_string()],
            repositories: None,
            unknown_project: "mobile".to_string(),
            expected_closure: BTreeMap::from([("mono".to_string(), head(&ws, "mono"))]),
            watched_roots: vec![ws.fixture.base.clone()],
            work_dir: work,
            // Learned from the published layout (`docs/` of `mono`).
            path_prefix: None,
        };
        let report = run_conformance(
            &adapter,
            &fixture,
            ConformanceOptions {
                isolation: Isolation::Sandbox,
            },
        )
        .await;
        log.line(format!("conformance of {label}:\n{report}"));
        assert!(checks::ALL.contains(&checks::PATH_PREFIX_PLAN));
        assert_eq!(
            report.outcome(checks::PATH_PREFIX_PLAN),
            Some(&CheckOutcome::Passed),
            "{label}:\n{report}"
        );
        assert!(report.passed(), "{label}:\n{report}");
    }
}

/// Editing a definition's selection, or moving one of its tracked refs, marks
/// that prepared starting point stale and no other; touching an unrelated
/// file of the workspace marks none.
/// @tag nsp1
#[tokio::test(flavor = "multi_thread")]
async fn e2e_nsp1_changed_definition_is_stale() {
    let mut log = TestLog::new("e2e_nsp1_changed_definition_is_stale");
    let ws = workspace(&mut log);
    let store = StampStore::new(ws.work.path().join("stamps"));
    let web = definition("web", repositories(&["app"]));
    let tools = definition("tools", repositories(&["tool"]));

    let stamp = |resolution: &NamedStartingPointResolution| {
        let heads = tracked_heads(resolution, &GitLsRemote::default()).expect("read tracked heads");
        PreparationStamp::of(resolution, heads)
    };
    let freshness = |name: &str, current: &PreparationStamp| {
        store.freshness(WORKSPACE, name, current).expect("freshness")
    };

    // Prepared: record both stamps.
    let base = snapshot(&ws).await;
    let web_base = resolve(&ws, &web, &base, &mut log).await.expect("web");
    let tools_base = resolve(&ws, &tools, &base, &mut log).await.expect("tools");
    let web_stamp = stamp(&web_base);
    let tools_stamp = stamp(&tools_base);
    // Vacuity guard: the stamps carry tracked refs (the members' `main`).
    assert_eq!(
        web_stamp.tracked_heads.keys().cloned().collect::<Vec<_>>(),
        vec!["app:main".to_string(), "lib:main".to_string()]
    );
    assert_eq!(web_stamp.tracked_heads["lib:main"], Some(head(&ws, "lib")));
    store.record(WORKSPACE, "web", &web_stamp).expect("record web");
    store.record(WORKSPACE, "tools", &tools_stamp).expect("record tools");
    assert_eq!(freshness("web", &web_stamp), Freshness::Current);
    assert_eq!(freshness("tools", &tools_stamp), Freshness::Current);

    // Negative control: an unrelated file of the workspace.
    ws.fixture
        .commit_files(&ws.fixture.root, &[("README.md", "unrelated\n")], "readme")
        .expect("commit an unrelated file");
    let touched = snapshot(&ws).await;
    assert_ne!(
        touched.source.commit, base.source.commit,
        "the workspace moved"
    );
    let web_touched = resolve(&ws, &web, &touched, &mut log).await.expect("web");
    let tools_touched = resolve(&ws, &tools, &touched, &mut log).await.expect("tools");
    assert_eq!(freshness("web", &stamp(&web_touched)), Freshness::Current);
    assert_eq!(
        freshness("tools", &stamp(&tools_touched)),
        Freshness::Current
    );

    // Editing web's selection marks web stale, and nothing else.
    let web_edited = definition("web", repositories(&["app", "tool"]));
    let edited = resolve(&ws, &web_edited, &touched, &mut log).await.expect("edited");
    match freshness("web", &stamp(&edited)) {
        Freshness::Stale { reasons } => {
            assert!(reasons.contains(&StaleReason::Definition), "{reasons:?}");
        }
        other => panic!("an edited selection is stale: {other:?}"),
    }
    assert_eq!(
        freshness("tools", &stamp(&tools_touched)),
        Freshness::Current
    );

    // Moving a tracked ref (lib's main, which web follows and tools does
    // not) marks web stale, and nothing else.
    let moved = ws
        .fixture
        .commit_and_push("lib", &[("src/main.txt", "lib v3\n")], "move main")
        .expect("move lib's main");
    let after = snapshot(&ws).await;
    let web_after = resolve(&ws, &web, &after, &mut log).await.expect("web");
    let tools_after = resolve(&ws, &tools, &after, &mut log).await.expect("tools");
    let web_after_stamp = stamp(&web_after);
    assert_eq!(web_after_stamp.tracked_heads["lib:main"], Some(moved));
    match freshness("web", &web_after_stamp) {
        Freshness::Stale { reasons } => {
            assert!(
                reasons.contains(&StaleReason::TrackedRefs {
                    refs: vec!["lib:main".to_string()]
                }),
                "{reasons:?}"
            );
            assert!(!reasons.contains(&StaleReason::Definition), "{reasons:?}");
        }
        other => panic!("a moved tracked ref is stale: {other:?}"),
    }
    assert_eq!(freshness("tools", &stamp(&tools_after)), Freshness::Current);
}
