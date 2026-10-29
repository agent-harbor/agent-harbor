// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA1: where the **workspace-file** scope sits in the precedence order, and that
//! pins set below it still bind it.
//!
//! `specs/Workspace-Repositories.md` §"Configuration source and precedence" places
//! the workspace file below User and above DB team:
//!
//! ```text
//! … 7. DB workspace   8. User   9. Workspace file   10. DB team   11. DB org   12. System
//! ```
//!
//! The test is a property over random layer contents: every one of the twelve
//! layers independently sets the key or not, and pins it or not. The expected
//! winner comes from [`SPEC_ORDER`], the precedence list transcribed from
//! `specs/Configuration.md` — **not** from `Scope`'s `Ord`, which is the thing
//! under test. Real files back the System, User, Repo, Repo-user and `--config`
//! layers; the database layers are injected as they are in production; the
//! workspace file goes through `load_all_with_workspace_file`.
//!
//! No mocks: the loader, merge and pin masking are the production ones.

use config_core::workspace_file::{
    LoadedRevision, SourceLocator, WORKSPACE_FILE_PATH, WorkspaceFileLayer,
};
use config_core::{FileLayerPolicy, InjectedLayer, Scope, load_all_with_workspace_file};
use proptest::prelude::*;
use proptest::test_runner::{Config as ProptestConfig, TestCaseError, TestRunner};
use serde_json::{Value as J, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The precedence list of `specs/Configuration.md` §"Configuration Layers and
/// Precedence", **highest first**, exactly as the spec writes it.
const SPEC_ORDER: [Scope; 12] = [
    Scope::Flags,
    Scope::CliConfig,
    Scope::Env,
    Scope::RepoUser,
    Scope::DbRepo,
    Scope::Repo,
    Scope::DbWorkspace,
    Scope::User,
    Scope::WorkspaceFile,
    Scope::DbTeam,
    Scope::DbOrg,
    Scope::System,
];

/// The key every layer contends for. An ordinary string preference, so the
/// security floor plays no part and only precedence and pins decide.
const KEY: &str = "editor";

/// What one layer does with [`KEY`].
#[derive(Clone, Copy, Debug)]
struct LayerContent {
    sets: bool,
    pins: bool,
}

/// A per-test log file under `target/test-logs`, named on failure only.
struct CaseLog {
    path: PathBuf,
    file: Mutex<std::fs::File>,
}

impl CaseLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/config-core");
        std::fs::create_dir_all(&dir).expect("create log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&dir)
            .expect("create log")
            .keep()
            .expect("persist log");
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    fn line(&self, text: &str) {
        let mut file = self.file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = writeln!(file, "{text}");
    }
}

impl Drop for CaseLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The value a layer writes, unique per scope so the winner is identifiable from
/// the merged document alone.
fn value_of(scope: Scope) -> String {
    format!("{}-editor", scope.policy_tag())
}

/// The layer's TOML/JSON document.
fn document(scope: Scope, content: LayerContent) -> J {
    let mut doc = serde_json::Map::new();
    if content.sets {
        doc.insert(KEY.to_string(), J::String(value_of(scope)));
    }
    if content.pins {
        doc.insert("enforced".to_string(), json!([KEY]));
    }
    J::Object(doc)
}

fn toml_of(doc: &J) -> String {
    toml::to_string(doc).expect("render TOML")
}

/// The layers whose pins are restricted: the repository's two files and this
/// test's workspace file, whose loaded revision is uncommitted and so untrusted
/// (`specs/Configuration.md` §"Non-overridable pins (generalized)": an untrusted
/// layer pins only a key it sets). Transcribed from the spec, not read from
/// `Scope::trust_tier`.
const UNTRUSTED: [Scope; 3] = [Scope::Repo, Scope::RepoUser, Scope::WorkspaceFile];

/// Whether `content`'s pin, declared by the layer at `scope`, is applied: a
/// trusted layer's always, an untrusted layer's only when it also sets the key
/// (X10 slice 2a; [`KEY`] is not security-critical).
fn pin_applies(scope: Scope, content: LayerContent) -> bool {
    content.pins && (content.sets || !UNTRUSTED.contains(&scope))
}

/// The expected outcome, computed from [`SPEC_ORDER`] alone.
///
/// An applied pin by layer `L` masks the key out of every layer above `L`, and
/// the lowest pin wins, so only layers at or below the lowest pinning layer can
/// contribute; among them the highest that sets the key wins.
fn expected_winner(contents: &[(Scope, LayerContent)]) -> Option<Scope> {
    let lowest_first: Vec<Scope> = SPEC_ORDER.iter().rev().copied().collect();
    let content_of = |scope: Scope| {
        contents
            .iter()
            .find(|(s, _)| *s == scope)
            .map(|(_, c)| *c)
            .expect("every scope has content")
    };
    let ceiling = lowest_first
        .iter()
        .position(|scope| pin_applies(*scope, content_of(*scope)))
        .unwrap_or(lowest_first.len() - 1);
    lowest_first[..=ceiling]
        .iter()
        .rev()
        .copied()
        .find(|scope| content_of(*scope).sets)
}

/// Load the twelve layers through the production loader.
fn resolve(dir: &Path, contents: &[(Scope, LayerContent)]) -> config_core::Resolved {
    let file = |name: &str, scope: Scope| -> Option<PathBuf> {
        let content = contents.iter().find(|(s, _)| *s == scope).map(|(_, c)| *c)?;
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, toml_of(&document(scope, content))).expect("write layer");
        Some(path)
    };
    let paths = config_core::paths::Paths {
        system: file("system.toml", Scope::System).expect("system"),
        user: file("user.toml", Scope::User).expect("user"),
        repo: file("repo/.agents/config.toml", Scope::Repo),
        repo_user: file("repo/.agents/config.user.toml", Scope::RepoUser),
        cli_config: file("cli-config.toml", Scope::CliConfig),
    };
    let content_of = |scope: Scope| contents.iter().find(|(s, _)| *s == scope).map(|(_, c)| *c);
    let injected: Vec<InjectedLayer> = [
        Scope::DbOrg,
        Scope::DbTeam,
        Scope::DbWorkspace,
        Scope::DbRepo,
    ]
    .into_iter()
    .filter_map(|scope| content_of(scope).map(|c| InjectedLayer::new(scope, document(scope, c))))
    .collect();
    let workspace = WorkspaceFileLayer {
        locator: SourceLocator {
            repository: ".".to_string(),
            path: WORKSPACE_FILE_PATH.to_string(),
        },
        origin: dir.join(WORKSPACE_FILE_PATH).display().to_string(),
        contents: toml_of(&document(
            Scope::WorkspaceFile,
            content_of(Scope::WorkspaceFile).expect("workspace file"),
        )),
        loaded_revision: LoadedRevision::Uncommitted,
        enrolled: None,
    };
    let flags = content_of(Scope::Flags).map(|c| document(Scope::Flags, c));
    load_all_with_workspace_file(
        &paths,
        flags.as_ref(),
        &injected,
        Some(&workspace),
        FileLayerPolicy::RejectInvalid,
    )
    .expect("every generated layer is valid")
}

/// THE PROPERTY. Workspace-file values beat DB team, DB org and System, lose to
/// User, DB workspace and every repo layer, and are still bound by pins set below
/// them.
///
/// Vacuity guards: the run must have produced cases in which the workspace file
/// wins outright, loses to a higher layer, and is masked by a lower pin; a
/// generator that never reached one of them would pass on a property it never
/// checked. The Env layer is the process environment — this test does not set
/// it — so an inherited `AH_EDITOR` is folded into the model rather than ignored.
///
/// Falsifying mutation: moving `Scope::WorkspaceFile` above `Scope::User` in the
/// enum turns this red, because the expected winner comes from the spec's list.
#[test]
fn test_workspace_file_scope_precedence_property() {
    let log = CaseLog::new("test_workspace_file_scope_precedence_property");
    let inherited_env = std::env::var("AH_EDITOR").ok();
    log.line(&format!("inherited AH_EDITOR: {inherited_env:?}"));

    let won = AtomicUsize::new(0);
    let lost_to_higher = AtomicUsize::new(0);
    let bound_by_lower_pin = AtomicUsize::new(0);

    let layer = (any::<bool>(), prop::bool::weighted(0.15))
        .prop_map(|(sets, pins)| LayerContent { sets, pins });
    // Env is the real environment and is not generated.
    let generated: Vec<Scope> = SPEC_ORDER.iter().copied().filter(|s| *s != Scope::Env).collect();
    let strategy = prop::collection::vec(layer, generated.len());

    let mut runner = TestRunner::new(ProptestConfig {
        cases: 384,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    let result = runner.run(&strategy, |layers| {
        let mut contents: Vec<(Scope, LayerContent)> =
            generated.iter().copied().zip(layers.iter().copied()).collect();
        contents.push((
            Scope::Env,
            LayerContent {
                sets: inherited_env.is_some(),
                pins: false,
            },
        ));
        let dir = tempfile::tempdir().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let resolved = resolve(dir.path(), &contents);
        let expected = expected_winner(&contents);
        let expected_value = expected.map(|scope| match (scope, &inherited_env) {
            (Scope::Env, Some(value)) => value.clone(),
            (scope, _) => value_of(scope),
        });
        let actual_value = resolved.json.get(KEY).and_then(J::as_str).map(str::to_string);
        let actual_winner = resolved.provenance.winner.get(KEY).copied();
        log.line(&format!(
            "case {contents:?}\n  expected {expected:?} {expected_value:?}\n  actual {actual_winner:?} {actual_value:?}"
        ));
        prop_assert_eq!(&actual_value, &expected_value, "merged value for {:?}", contents);
        prop_assert_eq!(actual_winner, expected, "provenance winner for {:?}", contents);

        // Classify the workspace file's fate for the vacuity guards, from the
        // model rather than from the result.
        let wf = contents.iter().find(|(s, _)| *s == Scope::WorkspaceFile).expect("wf").1;
        if wf.sets {
            let position = |scope: Scope| SPEC_ORDER.iter().position(|s| *s == scope).expect("listed");
            let pinned_below = contents.iter().any(|(scope, content)| {
                pin_applies(*scope, *content) && position(*scope) > position(Scope::WorkspaceFile)
            });
            if expected == Some(Scope::WorkspaceFile) {
                won.fetch_add(1, Ordering::Relaxed);
            } else if pinned_below {
                bound_by_lower_pin.fetch_add(1, Ordering::Relaxed);
            } else {
                lost_to_higher.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(())
    });
    if let Err(failure) = result {
        panic!("precedence property failed: {failure}");
    }

    let (won, lost, bound) = (
        won.load(Ordering::Relaxed),
        lost_to_higher.load(Ordering::Relaxed),
        bound_by_lower_pin.load(Ordering::Relaxed),
    );
    log.line(&format!(
        "won={won} lost_to_higher={lost} bound_by_lower_pin={bound}"
    ));
    assert!(won > 0, "no case had the workspace file win");
    assert!(
        lost > 0,
        "no case had the workspace file lose to a higher layer"
    );
    assert!(bound > 0, "no case had a lower pin bind the workspace file");
}

/// The workspace file's direct neighbours, spelled out once without the
/// generator: the cases the property is about, readable at a glance.
#[test]
fn workspace_file_neighbours_in_one_resolution() {
    let dir = tempfile::tempdir().expect("tempdir");
    let only = |set: &[Scope], pin: &[Scope]| -> Vec<(Scope, LayerContent)> {
        SPEC_ORDER
            .iter()
            .map(|scope| {
                (
                    *scope,
                    LayerContent {
                        sets: set.contains(scope),
                        pins: pin.contains(scope),
                    },
                )
            })
            .collect()
    };
    // An inherited `AH_EDITOR` is the Env layer, which outranks every layer
    // these cases set and pin nothing; it would win each of them.
    let env_wins = std::env::var_os("AH_EDITOR").is_some();
    let cases = [
        (
            only(&[Scope::WorkspaceFile, Scope::DbTeam], &[]),
            Some(Scope::WorkspaceFile),
        ),
        (
            only(&[Scope::WorkspaceFile, Scope::System], &[]),
            Some(Scope::WorkspaceFile),
        ),
        (
            only(&[Scope::WorkspaceFile, Scope::User], &[]),
            Some(Scope::User),
        ),
        (
            only(&[Scope::WorkspaceFile, Scope::DbWorkspace], &[]),
            Some(Scope::DbWorkspace),
        ),
        (
            only(&[Scope::WorkspaceFile, Scope::Repo], &[]),
            Some(Scope::Repo),
        ),
        (
            only(&[Scope::WorkspaceFile, Scope::DbTeam], &[Scope::DbTeam]),
            Some(Scope::DbTeam),
        ),
        // A pin set by the workspace file binds the User scope above it.
        (
            only(
                &[Scope::WorkspaceFile, Scope::User],
                &[Scope::WorkspaceFile],
            ),
            Some(Scope::WorkspaceFile),
        ),
    ];
    for (index, (contents, winner)) in cases.into_iter().enumerate() {
        let case_dir = dir.path().join(index.to_string());
        let resolved = resolve(&case_dir, &contents);
        let pinned = contents.iter().any(|(_, c)| c.pins);
        let winner = if env_wins && !pinned {
            Some(Scope::Env)
        } else {
            winner
        };
        assert_eq!(
            resolved.provenance.winner.get(KEY).copied(),
            winner,
            "case {index}: {contents:?}"
        );
    }
}
