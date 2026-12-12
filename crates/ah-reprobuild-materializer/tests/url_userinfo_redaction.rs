// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-664: no error of the Reprobuild adapter carries the user information
//! of a fetch URL (`https://user:secret@host/repo`).
//!
//! - Two projects that declare one repository differently are refused with
//!   both fetch URLs named: without their user information, also when the
//!   password holds a space, which ends the URL as a message quotes it.
//! - A fetch URL that cannot be fetched fails `resolve` with Git's argv and
//!   diagnostic: without its user information.
//! - A project's diagnostic that repeats a declared URL's user information
//!   without its scheme, as ssh does, loses it.
//! - A plan URL that cannot be cloned fails `materialize`: without its user
//!   information.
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
    ErrorCode, MaterializeParams, ProtocolError, ResolveParams, ResolveResult, SourceSpec,
};
use ah_reprobuild_materializer::ReprobuildMaterializer;
use ah_reprobuild_materializer::repro::{LIST_SCHEMA, RESOLVE_SCHEMA};
use serde_json::{Value, json};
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

/// The resolve report of a project that declares the one repository `lib`,
/// fetched from `url`.
fn resolved(url: &str) -> Value {
    json!({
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
    })
}

/// A metadata repository with one commit, and a `repro` stub whose catalog
/// is `projects`: each `(name, fetch URL)` declares the one repository `lib`
/// with that fetch URL.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new(projects: &[(&str, &str)]) -> Self {
        let reports: Vec<_> = projects.iter().map(|(name, url)| (*name, resolved(url))).collect();
        Self::with_reports(&reports)
    }

    /// The fixture whose catalog is `reports`: each `(name, report)` is what
    /// `repro ws projects resolve` prints for that project.
    fn with_reports(reports: &[(&str, Value)]) -> Self {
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
        let sets: Vec<_> = reports
            .iter()
            .map(|(name, _)| json!({ "name": name, "defined": true }))
            .collect();
        std::fs::write(
            stub.join("list.json"),
            json!({ "schema": LIST_SCHEMA, "sets": sets }).to_string(),
        )
        .expect("the catalog report");
        for (name, report) in reports {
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
    match fixture.resolve() {
        Ok(result) => panic!("resolve succeeded: {result:?}"),
        Err(error) => check_error(log, &error, code, named),
    }
}

/// Check that `error` has `code`, names every one of `named` and carries no
/// user information.
fn check_error(log: &mut TestLog, error: &ProtocolError, code: ErrorCode, named: &[&str]) {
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

/// SEC-664: the password of a declared fetch URL holds a space, so the
/// refusal that quotes the URL cuts it there: the URL as `repro` declared it
/// still loses its user information whole.
#[test]
fn a_password_with_a_space_never_reaches_a_refusal() {
    let mut log = TestLog::new("a_password_with_a_space_never_reaches_a_refusal");
    let fixture = Fixture::new(&[
        ("a", "https://user:secret word@host/repo"),
        ("b", "https://host/other"),
    ]);
    check_refusal(
        &mut log,
        &fixture,
        ErrorCode::InvalidMembership,
        &["https://host/repo", "https://host/other"],
    );
}

/// SEC-664: project `a` declares an `ssh://` fetch URL with user information
/// and project `b` does not resolve, with a diagnostic that repeats it as ssh
/// does, without its scheme: the refusal names the host without it.
#[test]
fn an_ssh_echo_of_a_declared_url_never_reports_its_userinfo() {
    let mut log = TestLog::new("an_ssh_echo_of_a_declared_url_never_reports_its_userinfo");
    let fixture = Fixture::with_reports(&[
        ("a", resolved("ssh://user:secret@host/repo")),
        (
            "b",
            json!({
                "schema": RESOLVE_SCHEMA,
                "status": "error",
                "error": "cannot fetch lib: user:secret@host: Permission denied (publickey).",
            }),
        ),
    ]);
    check_refusal(
        &mut log,
        &fixture,
        ErrorCode::InvalidMembership,
        &["cannot fetch lib: host: Permission denied"],
    );
}

/// SEC-664: the plan's one repository is fetched from a URL whose password
/// holds a space and which names no repository: the `materialize` failure
/// names the URL without its user information. (A `file://` URL fails
/// offline; Git ignores its user information.)
#[test]
fn a_failed_materialize_never_reports_the_plan_url_userinfo() {
    let mut log = TestLog::new("a_failed_materialize_never_reports_the_plan_url_userinfo");
    let scratch = tempfile::tempdir().expect("a temporary directory");
    let missing = scratch.path().join("missing.git");
    let destination = scratch.path().join("destination");
    std::fs::create_dir(&destination).expect("the destination");
    let params: MaterializeParams = serde_json::from_value(json!({
        "plan": {
            "snapshot_id": "snapshot",
            "projects": ["a"],
            "catalog": [],
            "repositories": [{
                "id": "lib",
                "path": "lib",
                "url": format!("file://user:{SECRET} word@{}", missing.display()),
                "commit": "0123456789abcdef0123456789abcdef01234567",
                "depends_on": [],
                "reasons": [],
            }],
            "build_inputs": [],
            "required_credentials": [],
            "required_capabilities": [],
        },
        "destination": destination.display().to_string(),
        "invocation_key": "invocation",
    }))
    .expect("a plan");
    match ReprobuildMaterializer.materialize(&json!({}), params) {
        Ok(result) => panic!("materialize succeeded: {result:?}"),
        Err(error) => check_error(
            &mut log,
            &error,
            ErrorCode::MaterializeFailed,
            &[&format!("file://{}", missing.display())],
        ),
    }
}
