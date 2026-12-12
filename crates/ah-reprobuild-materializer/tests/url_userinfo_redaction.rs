// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! #664: no error of the Reprobuild adapter carries the user information of
//! a fetch URL (`https://user:secret@host/repo`).
//!
//! - Two projects that declare one repository differently are refused with
//!   both fetch URLs named: without their user information.
//! - A fetch URL that cannot be fetched fails `resolve` with Git's argv and
//!   diagnostic: without its user information.
//!
//! Each case asserts that the redacted URL is still named, so an error that
//! stops quoting the URL at all cannot pass for a redacted one.
//!
//! # Mocks
//!
//! `repro` is a stub that prints, from files beside it, the reports `repro
//! ws projects list --json` and `repro ws projects resolve --json <project>`
//! print: real Reprobuild resolves one repo fragment to one declaration, so
//! no real metadata makes two projects disagree about it. The metadata
//! repository is a real Git repository, fetched by the adapter's own code,
//! and the adapter is called through the trait its binary serves.

#![cfg(unix)]

mod support;

use ah_process_output::ReliableOutput as _;
use ah_project_materializer::adapter::ProjectMaterializerAdapter;
use ah_project_materializer::protocol::{
    ErrorCode, ProtocolError, ResolveParams, ResolveResult, SourceSpec,
};
use ah_reprobuild_materializer::ReprobuildMaterializer;
use ah_reprobuild_materializer::repro::{LIST_SCHEMA, RESOLVE_SCHEMA};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::TestLog;

/// The credential that must never be reported.
const SECRET: &str = "secret";

/// The stub: each command's report is a file beside the script.
const REPRO_STUB: &str = r#"#!/bin/sh
# `repro ws projects list --json` and `repro ws projects resolve --json
# <project>`, answered from list.json and <project>.json beside this script.
dir=$(dirname "$0")
case "$1 $2 $3" in
"ws projects list") exec cat "$dir/list.json" ;;
"ws projects resolve")
	for project; do :; done
	exec cat "$dir/$project.json"
	;;
esac
echo "repro stub: unexpected arguments: $*" >&2
exit 2
"#;

/// Run the fixture's Git in `dir`, without inherited variables that would
/// point it at another repository.
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .reliable_output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A metadata repository with one commit, and a `repro` stub whose catalog
/// is `projects`: each `(name, fetch URL)` declares the one repository `lib`
/// with that fetch URL.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new(projects: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let metadata = dir.path().join("metadata");
        git(dir.path(), &["init", "--quiet", "metadata"]);
        git(
            &metadata,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "metadata",
            ],
        );
        let stub = dir.path().join("repro");
        std::fs::create_dir_all(&stub).expect("the stub directory");
        let sets: Vec<_> = projects
            .iter()
            .map(|(name, _)| json!({ "name": name, "defined": true }))
            .collect();
        std::fs::write(
            stub.join("list.json"),
            json!({ "schema": LIST_SCHEMA, "sets": sets }).to_string(),
        )
        .expect("the catalog report");
        for (name, url) in projects {
            let report = json!({
                "schema": RESOLVE_SCHEMA,
                "status": "resolved",
                "repos": [{
                    "name": "lib",
                    "path": "lib",
                    "fetchUrl": url,
                    "revision": "main",
                    "branch": "main",
                    "vcs": "git",
                }],
            });
            std::fs::write(stub.join(format!("{name}.json")), report.to_string())
                .expect("a resolve report");
        }
        let script = stub.join("repro");
        std::fs::write(&script, REPRO_STUB).expect("the stub");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stub is executable");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `resolve` the metadata at `HEAD`, as the binary would.
    fn resolve(&self) -> Result<ResolveResult, ProtocolError> {
        ReprobuildMaterializer.resolve(
            &json!({ "repro": self.path("repro").join("repro") }),
            ResolveParams {
                source: SourceSpec {
                    repository: self.path("metadata").display().to_string(),
                    revision: "HEAD".to_string(),
                },
                cache_dir: self.path("cache").display().to_string(),
            },
        )
    }
}

/// Check that `resolve` of `fixture` fails with `code` and an error that
/// names every one of `named` and carries no user information.
fn check_refusal(log: &mut TestLog, fixture: &Fixture, code: ErrorCode, named: &[&str]) {
    let error = match fixture.resolve() {
        Ok(result) => panic!("resolve succeeded: {result:?}"),
        Err(error) => error,
    };
    log.line(format!("{error}"));
    let see = format!("see {}", log.path().display());
    assert!(
        !error.message.contains(SECRET),
        "the error carries the user information of a fetch URL; {see}"
    );
    assert_eq!(error.code, code, "the refusal it is; {see}");
    for url in named {
        assert!(error.message.contains(url), "the error names {url}; {see}");
    }
}

/// Two projects declare the repository `lib` with different fetch URLs, one
/// with user information: the refusal names both, without it.
#[test]
fn a_differing_declaration_never_reports_the_fetch_url_userinfo() {
    let mut log = TestLog::new("a_differing_declaration_never_reports_the_fetch_url_userinfo");
    let fixture = Fixture::new(&[
        ("a", "https://user:secret@host/repo"),
        ("b", "https://host/other"),
    ]);
    check_refusal(
        &mut log,
        &fixture,
        ErrorCode::InvalidMembership,
        &["https://host/repo", "https://host/other"],
    );
}

/// The one repository's fetch URL, with user information, names a
/// repository that does not exist: the fetch failure names the URL without
/// it. (A `file://` URL fails offline; Git ignores its user information.)
#[test]
fn a_failed_fetch_never_reports_the_fetch_url_userinfo() {
    let mut log = TestLog::new("a_failed_fetch_never_reports_the_fetch_url_userinfo");
    let scratch = tempfile::tempdir().expect("a temporary directory");
    let missing = scratch.path().join("missing.git");
    let url = format!("file://user:{SECRET}@{}", missing.display());
    let fixture = Fixture::new(&[("a", url.as_str())]);
    check_refusal(
        &mut log,
        &fixture,
        ErrorCode::ResolveFailed,
        &[&format!("file://{}", missing.display())],
    );
}
