// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The refusal of a session placed on an executor, asked with the settings of a
//! real database.

use super::*;
use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
use serde_json::json;

const ORG: &str = "4b2a9c6e-1d3f-4a5b-8c7d-9e0f1a2b3c4d";

async fn a_server() -> AppState {
    let config = crate::config::ServerConfig::default();
    crate::mock_dependencies::MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state()
}

/// Write `mode` into the settings of `scope`.
async fn set(state: &AppState, scope: FragmentScope, key: &str, mode: &str) {
    let fragment = NewConfigFragment {
        scope,
        scope_key: key.to_string(),
        fragment_name: "shield".to_string(),
        document: json!({ "secret-shielding": { "mode": mode } }),
        enforced: Vec::new(),
        updated_by: None,
    };
    let store = ConfigFragmentsStore::new(state.db.pool());
    store.upsert_fragment(ORG, &fragment).await.expect("write the settings");
}

fn a_session() -> SessionConfigScope {
    SessionConfigScope {
        org_id: ORG.to_string(),
        team_id: Some("team-1".to_string()),
        workspace_uid: Some("ws-1".to_string()),
        repo_key: Some("7".to_string()),
    }
}

/// Each layer of the database by name: `strict` is refused also below a lower
/// value, and `on` where it wins. The answer names the layer.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_placement_is_refused_for_each_layer_of_the_database() {
    let layers = [
        (FragmentScope::Org, "", "the organization's settings"),
        (FragmentScope::Team, "team-1", "the team's settings"),
        (FragmentScope::Workspace, "ws-1", "the workspace's settings"),
        (FragmentScope::Repo, "7", "the repository's settings"),
    ];
    for (scope, key, place) in layers {
        let state = a_server().await;
        refuse_a_placement(&state, &a_session())
            .await
            .expect("nobody asks for the shield");
        for mode in ["strict", "on"] {
            set(&state, scope, key, mode).await;
            let refused = refuse_a_placement(&state, &a_session()).await.expect_err(place);
            let ServerError::BadRequest(text) = refused else {
                panic!("{place}: {refused}");
            };
            assert!(text.contains(place), "{mode}: {text}");
            assert!(text.contains("nothing was started"), "{mode}: {text}");
        }
        set(&state, scope, key, "off").await;
        refuse_a_placement(&state, &a_session()).await.expect("`off` asks for nothing");
    }
    let state = a_server().await;
    set(&state, FragmentScope::Org, "", "strict").await;
    set(&state, FragmentScope::Repo, "7", "off").await;
    let refused = refuse_a_placement(&state, &a_session()).await.expect_err("a lower value");
    assert!(refused.to_string().contains("the organization's settings"));
}

/// The server's own variable.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_placement_is_refused_for_the_servers_variable() {
    let state = a_server().await;
    let inputs =
        crate::task_config::gather_task_config_inputs(state.db.as_ref(), &a_session(), None)
            .await
            .expect("inputs");
    let resolved = crate::task_config::resolve_task_configuration_blocking(inputs, Vec::new())
        .await
        .expect("resolves");
    for mode in ["on", "strict", "no-such-mode"] {
        let text = refusal_of_a_placement(&resolved, Some(mode.as_ref()))
            .unwrap_or_else(|| panic!("the variable {mode}: placed"));
        assert!(text.contains(MODE_VARIABLE), "{mode}: {text}");
        assert!(!text.contains("no-such-mode"), "{text}");
    }
    for mode in [None, Some("off")] {
        let variable = mode.map(std::ffi::OsStr::new);
        assert_eq!(refusal_of_a_placement(&resolved, variable), None);
    }
}
