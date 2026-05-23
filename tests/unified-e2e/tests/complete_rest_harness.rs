// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification tests for Complete REST API M0 harness foundation.

use std::path::PathBuf;
use unified_e2e::complete_rest::{
    CompleteRestHarness, verify_coverage_matrix, verify_coverage_matrix_green,
    verify_rest_api_no_todo_markers as check_rest_api_no_todo_markers,
    verify_rest_api_planned_status_annotations as check_rest_api_planned_status_annotations,
};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    manifest_dir()
        .parent()
        .and_then(|p| p.parent())
        .expect("unified-e2e crate is under tests/unified-e2e")
        .to_path_buf()
}

fn fixture_dir() -> PathBuf {
    manifest_dir().join("fixtures/seeded-workspace")
}

fn foundation_scenario() -> PathBuf {
    manifest_dir().join("scenarios/complete-rest-harness-foundation.yaml")
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::file_serial(complete_rest_harness)]
async fn e2e_complete_rest_harness_loads_scenario() {
    let harness = CompleteRestHarness::new(fixture_dir());
    let run = harness
        .run_file(&foundation_scenario())
        .await
        .expect("focused Complete REST scenario should pass");

    assert_eq!(run.scenario_name, "complete-rest-harness-foundation");
    assert!(
        run.evidence_dir.join("complete-rest-scenario.yaml").exists(),
        "evidence should include source scenario at {}",
        run.evidence_dir.display()
    );
    assert!(
        run.evidence_dir.join("requests.jsonl").exists(),
        "evidence should include request log"
    );
}

#[test]
fn verify_complete_rest_coverage_matrix() {
    let root = repo_root();
    verify_coverage_matrix(
        &root.join("tests/unified-e2e/complete-rest-coverage.yaml"),
        &root.join("crates/ah-rest-server/src/server.rs"),
    )
    .expect("coverage matrix must cover every implemented REST endpoint");
}

#[test]
fn verify_complete_rest_coverage_matrix_green() {
    let root = repo_root();
    verify_coverage_matrix_green(
        &root.join("tests/unified-e2e/complete-rest-coverage.yaml"),
        &root.join("crates/ah-rest-server/src/server.rs"),
    )
    .expect("M16 coverage matrix gate must cover all REST endpoints and Task Details features");
}

#[test]
fn verify_rest_api_planned_status_annotations() {
    let root = repo_root();
    check_rest_api_planned_status_annotations(
        &root.join("specs/Public/REST-Service/API.md"),
        &root.join("crates/ah-rest-server/src/server.rs"),
        &root.join("specs/Public/Complete-REST-API.milestones.org"),
    )
    .expect("API.md planned-status notes must remain accurate");
}

#[test]
fn verify_rest_api_no_todo_markers() {
    let root = repo_root();
    check_rest_api_no_todo_markers(&root.join("specs/Public/REST-Service/API.md"))
        .expect("API.md must not contain unresolved TODO markers");
}

#[test]
fn complete_rest_m13_does_not_define_open_ide_endpoint() {
    let root = repo_root();
    let server_routes = std::fs::read_to_string(root.join("crates/ah-rest-server/src/server.rs"))
        .expect("server routes should be readable");
    let coverage_matrix =
        std::fs::read_to_string(root.join("tests/unified-e2e/complete-rest-coverage.yaml"))
            .expect("coverage matrix should be readable");
    let forbidden_fragments = ["/open/ide", "/open-ide", "/ide/open", "/ide"];

    for fragment in forbidden_fragments {
        assert!(
            !server_routes.contains(fragment),
            "M13 is client-only; server.rs must not register an Open IDE endpoint containing {fragment}"
        );
    }

    for line in coverage_matrix
        .lines()
        .filter(|line| line.trim_start().starts_with("- endpoint:"))
    {
        let endpoint = line.to_ascii_lowercase();
        assert!(
            !endpoint.contains("/open/ide")
                && !endpoint.contains("/open-ide")
                && !endpoint.contains("/ide/open")
                && !endpoint.ends_with("/ide"),
            "M13 must not add a fake REST coverage endpoint for Open IDE: {line}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::file_serial(complete_rest_harness)]
async fn e2e_complete_rest_harness_captures_evidence_bundle() {
    let failing = r#"
name: complete-rest-intentional-failure
seedFiles:
  - path: evidence/seed.txt
    content: "evidence seed"
llmScenario:
  name: complete-rest-intentional-failure-llm
  timeline: []
restActions:
  - name: healthz
    method: GET
    path: /api/v1/healthz
    expectStatus: 200
sseAssertions: []
filesystemAssertions:
  - name: intentionally-missing-file
    path: evidence/missing.txt
    exists: true
webuiAssertions: []
"#;

    let harness = CompleteRestHarness::new(fixture_dir());
    let err = harness
        .run_yaml(failing)
        .await
        .expect_err("scenario should fail at filesystem assertion");

    assert!(
        err.message().contains("intentionally-missing-file"),
        "failure should identify the compact failing assertion: {}",
        err
    );

    let evidence_dir = err.evidence_dir().expect("failure should include evidence dir");
    assert!(
        evidence_dir.exists(),
        "evidence dir should exist: {}",
        evidence_dir.display()
    );

    for file in [
        "complete-rest-scenario.yaml",
        "scenario.yaml",
        "requests.jsonl",
        "sse-excerpts.jsonl",
        "workspace-before.tar.gz",
        "workspace-after.tar.gz",
        "workspace-listing.txt",
        "SUMMARY.md",
        "proxy.log",
    ] {
        assert!(
            evidence_dir.join(file).exists(),
            "evidence file missing: {} in {}",
            file,
            evidence_dir.display()
        );
    }

    let request_log =
        std::fs::read_to_string(evidence_dir.join("requests.jsonl")).expect("read request log");
    assert!(
        request_log.contains("requestId"),
        "request log should include request IDs"
    );
    assert!(
        request_log.len() < 16 * 1024,
        "request evidence should stay compact for console-friendly failure triage"
    );
}
