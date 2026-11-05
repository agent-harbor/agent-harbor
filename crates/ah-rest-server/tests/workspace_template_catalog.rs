// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/extensions?category=workspace-template` (Workspace Templates
//! M6) over a real REST server.
//!
//! No mocks of the unit under test: a real server (the `MockServerDependencies`
//! fixture only supplies the in-process database and local-mode wiring, as in
//! every sibling REST test) answering from the REAL embedded `ah-lib`
//! templates, compared with the manifests `ah workspace templates list` reads.

use std::time::Duration;

use ah_extensions::builtin::BuiltinCatalog;
use ah_rest_api_contract::org::{
    ExtensionCatalogSource, OrgAutonomyMode, WorkspaceTemplateCatalogResponse,
};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::{Client, StatusCode};

async fn spawn_server() -> (String, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while client.get(format!("{base}/api/v1/healthz")).send().await.is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base, handle)
}

#[tokio::test]
async fn test_list_extensions_by_workspace_template_category_serves_the_builtin_templates() {
    let (base, handle) = spawn_server().await;
    let response = Client::new()
        .get(format!(
            "{base}/api/v1/extensions?category=workspace-template"
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::OK);
    let catalog: WorkspaceTemplateCatalogResponse = response.json().await.expect("json");
    assert!(
        catalog.problems.is_empty(),
        "problems: {:?}",
        catalog.problems
    );

    let names: Vec<&str> = catalog.extensions.iter().map(|e| e.name.as_str()).collect();
    for expected in [
        "engineering-department",
        "finance-and-legal",
        "marketing-and-docs",
        "solo-full-company",
        "zero-human-company",
        "zero-human-maintainer",
    ] {
        assert!(
            names.contains(&expected),
            "{expected} missing from {names:?}"
        );
    }
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "templates are sorted by name");

    // The wire entry is the manifest's own data.
    let embedded = BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
    let manifest = &embedded.get("zero-human-company").expect("built-in").manifest;
    let spec = manifest.workspace_template.as_ref().expect("template");
    let entry = catalog
        .extensions
        .iter()
        .find(|e| e.name == "zero-human-company")
        .expect("zero-human-company");
    assert_eq!(entry.autonomy_mode, OrgAutonomyMode::ZeroHuman);
    assert_eq!(entry.source, ExtensionCatalogSource::BuiltIn);
    assert!(entry.categories.contains(&"workspace-template".to_string()));
    assert_eq!(entry.roles.len(), spec.roles.len());
    assert_eq!(entry.schedules.len(), spec.schedules.len());
    assert_eq!(entry.directories.len(), spec.directories.len());
    assert_eq!(entry.options.len(), manifest.options.len());
    assert_eq!(entry.recommended_connectors, spec.recommended_connectors);
    assert!(!entry.roles.is_empty() && !entry.schedules.is_empty());

    let department_owner = catalog
        .extensions
        .iter()
        .find(|e| e.name == "solo-full-company")
        .expect("solo-full-company");
    assert_eq!(
        department_owner.autonomy_mode,
        OrgAutonomyMode::DepartmentOwner
    );

    handle.abort();
}

#[tokio::test]
async fn test_list_extensions_refuses_a_missing_or_unserved_category() {
    let (base, handle) = spawn_server().await;
    let client = Client::new();
    for url in [
        format!("{base}/api/v1/extensions"),
        format!("{base}/api/v1/extensions?category=practice"),
    ] {
        let response = client.get(&url).send().await.expect("request");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{url}");
    }
    handle.abort();
}
