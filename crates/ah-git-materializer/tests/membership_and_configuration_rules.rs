// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plain Git adapter's rules that need no Git
//! (`specs/Workspace-Repositories.md` § "Project materializer protocol",
//! "Plain Git adapter"):
//!
//! - the membership file's checks of repository IDs, URLs and refs;
//! - that every operation refuses an invalid configuration before anything
//!   else.
//!
//! Each test pins a documented behaviour that a `cargo mutants` pass over the
//! crate left unpinned; the commit that added a test names the mutants it
//! kills.
//!
//! # Mocks
//!
//! None. `Membership::parse` is a pure function of its text, and every
//! operation called here is refused before it runs Git or touches the
//! filesystem.

mod support;

use ah_git_materializer::membership::{DEFAULT_MEMBERSHIP_PATH, Membership};
use ah_git_materializer::{GitMaterializer, GitMaterializerConfig};
use ah_project_materializer::adapter::ProjectMaterializerAdapter;
use ah_project_materializer::protocol::{
    DescribeParams, ErrorCode, MaterializeParams, Plan, PlanParams, ResolutionSnapshot,
    ResolveParams, ResolvedSource, SourceSpec,
};
use serde_json::{Value, json};
use support::TestLog;

/// The directory of these tests' logs.
const SUITE: &str = "plain-git-rules";

/// A membership file with the single repository `id`, whose `url` and
/// optional `ref` are given. Literal TOML strings, so nothing is escaped.
fn one_repository(id: &str, url: &str, git_ref: Option<&str>) -> String {
    let mut text = format!("[repositories.'{id}']\npath = 'r'\nurl = '{url}'\n");
    if let Some(git_ref) = git_ref {
        text.push_str(&format!("ref = '{git_ref}'\n"));
    }
    text
}

/// A repository ID starts with a letter or a digit, continues with letters,
/// digits, `.`, `_` and `-`, and is at most 128 bytes long. Any other ID is
/// refused as an error of the membership file, naming the rule.
/// @tag materializer
/// @tag plain-git
#[test]
fn repository_ids_are_checked() {
    let mut log = TestLog::new(SUITE, "repository_ids_are_checked");
    let longest = "a".repeat(128);
    for id in ["a", "Z9", "0lib", "lib.core_v2-rc", longest.as_str()] {
        let parsed = Membership::parse(&one_repository(id, "u", None));
        log.line(format!("{id:?}: {parsed:?}"));
        let membership = parsed.unwrap_or_else(|e| panic!("repository ID {id:?} refused: {e}"));
        assert!(membership.repositories.contains_key(id), "{id:?}");
    }
    let too_long = "a".repeat(129);
    for id in [
        "",
        "-lib",
        ".lib",
        "_lib",
        "lib core",
        "lib/core",
        "lib:core",
        "bibliothèque",
        too_long.as_str(),
    ] {
        let parsed = Membership::parse(&one_repository(id, "u", None));
        log.line(format!("{id:?}: {parsed:?}"));
        let Err(error) = parsed else {
            panic!("repository ID {id:?} accepted");
        };
        assert!(error.contains("repository ID"), "{id:?}: {error}");
    }
}

/// A repository's `url` and `ref` are refused when blank or when they start
/// with `-`, which Git would read as an option; a `-` elsewhere is fine, and
/// `ref` defaults to `HEAD`.
/// @tag materializer
/// @tag plain-git
#[test]
fn urls_and_refs_may_not_be_blank_or_look_like_options() {
    let mut log = TestLog::new(SUITE, "urls_and_refs_may_not_be_blank_or_look_like_options");
    for (url, git_ref, expected_ref) in [
        ("https://example.invalid/r.git", None, "HEAD"),
        ("/srv/git/r-1.git", Some("main"), "main"),
        ("file:///srv/git/r.git", Some("release-1.0"), "release-1.0"),
        ("r", Some("refs/tags/v1"), "refs/tags/v1"),
    ] {
        let parsed = Membership::parse(&one_repository("r", url, git_ref));
        log.line(format!("url {url:?}, ref {git_ref:?}: {parsed:?}"));
        let membership = parsed.unwrap_or_else(|e| panic!("url {url:?} refused: {e}"));
        let entry = &membership.repositories["r"];
        assert_eq!(entry.url, url);
        assert_eq!(entry.git_ref, expected_ref);
    }
    for url in ["", "   ", "-u", "--upload-pack=false"] {
        let parsed = Membership::parse(&one_repository("r", url, None));
        log.line(format!("url {url:?}: {parsed:?}"));
        let Err(error) = parsed else {
            panic!("url {url:?} accepted");
        };
        assert!(error.contains("invalid url"), "{url:?}: {error}");
    }
    for git_ref in ["", "  ", "-b", "--output=false"] {
        let parsed = Membership::parse(&one_repository("r", "u", Some(git_ref)));
        log.line(format!("ref {git_ref:?}: {parsed:?}"));
        let Err(error) = parsed else {
            panic!("ref {git_ref:?} accepted");
        };
        assert!(error.contains("invalid ref"), "{git_ref:?}: {error}");
    }
}

/// Every operation checks its configuration before anything else: an unknown
/// or misspelled key, a value of the wrong type, or a configuration that is
/// not an object is `invalid-configuration`, even in a request each operation
/// would refuse for another reason. `{}` is the default configuration, whose
/// membership file is `.agents/projects.toml`.
/// @tag materializer
/// @tag plain-git
#[test]
fn every_operation_refuses_an_invalid_configuration_first() {
    let mut log = TestLog::new(
        SUITE,
        "every_operation_refuses_an_invalid_configuration_first",
    );
    // With the default configuration, `resolve` refuses the relative cache,
    // `plan` the snapshot of another materializer and `materialize` the
    // relative destination.
    let resolve = || ResolveParams {
        source: SourceSpec {
            repository: "/nonexistent/source".to_string(),
            revision: "HEAD".to_string(),
        },
        cache_dir: "relative/cache".to_string(),
    };
    let plan = || PlanParams {
        snapshot: ResolutionSnapshot {
            id: "sha256:0".to_string(),
            materializer: "reprobuild".to_string(),
            source: ResolvedSource {
                repository: "/nonexistent/source".to_string(),
                revision: "HEAD".to_string(),
                commit: "0".repeat(40),
            },
            data: json!({}),
        },
        projects: vec!["web".to_string()],
        repositories: None,
        paths: None,
    };
    let materialize = || MaterializeParams {
        plan: Plan {
            snapshot_id: "sha256:0".to_string(),
            projects: Vec::new(),
            catalog: Vec::new(),
            repositories: Vec::new(),
            build_inputs: Vec::new(),
            required_credentials: Vec::new(),
            required_capabilities: Vec::new(),
            path_selection: None,
        },
        destination: "relative/destination".to_string(),
        invocation_key: "key".to_string(),
    };
    let outcomes = |config: &Value| {
        [
            (
                "describe",
                GitMaterializer.describe(config, DescribeParams {}).err(),
            ),
            ("resolve", GitMaterializer.resolve(config, resolve()).err()),
            ("plan", GitMaterializer.plan(config, plan()).err()),
            (
                "materialize",
                GitMaterializer.materialize(config, materialize()).err(),
            ),
        ]
        .map(|(operation, error)| (operation, error.map(|error| error.code)))
    };

    let default = outcomes(&json!({}));
    log.line(format!("default configuration: {default:?}"));
    assert_eq!(
        default,
        [
            ("describe", None),
            ("resolve", Some(ErrorCode::InvalidRequest)),
            ("plan", Some(ErrorCode::InvalidRequest)),
            ("materialize", Some(ErrorCode::MaterializeFailed)),
        ]
    );
    assert_eq!(
        serde_json::from_value::<GitMaterializerConfig>(json!({})).expect("{}"),
        GitMaterializerConfig::default()
    );
    assert_eq!(
        GitMaterializerConfig::default().membership_path,
        ".agents/projects.toml"
    );

    for config in [
        json!({ "membership_path": DEFAULT_MEMBERSHIP_PATH }),
        json!({ "membership-path": 7 }),
        json!({ "membership-path": DEFAULT_MEMBERSHIP_PATH, "build": "make" }),
        json!(DEFAULT_MEMBERSHIP_PATH),
        Value::Null,
    ] {
        let refused = outcomes(&config);
        log.line(format!("{config}: {refused:?}"));
        for (operation, code) in refused {
            assert_eq!(
                code,
                Some(ErrorCode::InvalidConfiguration),
                "{operation} with the configuration {config}"
            );
        }
    }
}
