// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Existing REST output-mode contract, through real HTTP and durable SQLite.
//! No dependency, database, transport or configuration is mocked. Production
//! read-only dependency construction deliberately leaves queued drafts unexecuted
//! so this test isolates admission and cold reload; IsoNim's official-provider
//! scenarios cover actual executor/process continuity and closure separately.
//! @spec specs/Output-Modes.md
//! @spec specs/REST-Service/API.md

use ah_local_db::Database;
use ah_rest_api_contract::OutputConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use reqwest::Client;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn rest_session_omitted_false_and_true_survive_cold_reload() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        directory.path().join("rest-output.sqlite").display()
    );
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: url.clone(),
        deployment_mode: DeploymentMode::SingleUser,
        ..Default::default()
    };
    let dependencies = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (state, background) = dependencies.into_state_with_abort_handles();
    let store = state.session_store.clone();
    let server = Server::with_state(config, state).await?.bind().await?;
    let base = format!("http://{}", server.local_addr());
    let task = tokio::spawn(async move { server.serve().await });
    // All assertions execute inside this result so every failure still stops
    // and joins the actual owned HTTP server/background workers.
    let result: anyhow::Result<()> = async {
        let client = Client::new();
        for requested in [None, Some(false), Some(true)] {
            let mut request = json!({"prompt":"Preserve this deterministic REST output mode without executing a draft."});
            if let Some(non_interactive) = requested {
                request["output"] = json!({"format":"text", "flavor":"native", "nonInteractive":non_interactive});
            }
            let response = client.post(format!("{base}/api/v1/sessions")).json(&request).send().await?;
            assert!(response.status().is_success(), "REST create status: {}", response.status());
            let response: serde_json::Value = response.json().await?;
            let id = response["session_id"].as_str().expect("real REST session id");
            let expected = Some(OutputConfig {non_interactive: requested.unwrap_or(false), ..Default::default()});
            let warm = store.get_session(id).await?.expect("created session");
            assert_eq!(warm.output, expected);
            assert_eq!(warm.non_interactive(), requested.unwrap_or(false));
            let reopened = Arc::new(Database::open(&url, &Default::default()).await?);
            let cold = DatabaseSessionStore::new(reopened);
            let restored = cold.get_session(id).await?.expect("durable REST session");
            assert_eq!(restored.output, expected, "manual REST writer must preserve mode");
            assert_eq!(restored.non_interactive(), requested.unwrap_or(false));
        }
        Ok(())
    }.await;
    task.abort();
    assert!(task.await.expect_err("owned server task aborted").is_cancelled());
    for worker in &background {
        worker.abort();
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while background.iter().any(|worker| !worker.is_finished()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("owned background workers must finish after abort");
    result
}
