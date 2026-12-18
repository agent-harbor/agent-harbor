// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The environment-config client against the fixture server
//! (`tests/common/mod.rs`, which says why a fixture server is used and what
//! semantics it reproduces).

mod common;

use std::time::Duration;

use ah_codex_cloud::client::resolve_base_url;
use ah_codex_cloud::{
    AccessToken, CodexCloudError, CodexEnv, CodexLogin, EgressRule, EnvironmentClient,
    EnvironmentSettings, EnvironmentUpdate, ListScope, MetadataChange, NetworkPolicy, PublishWait,
    Repository, SettingsChange, ShareSettings,
};
use common::{ACCOUNT, Faults, Fixture, TOKEN};
use serde_json::json;

fn login() -> CodexLogin {
    CodexLogin {
        access_token: AccessToken::new(TOKEN),
        account_id: ACCOUNT.into(),
    }
}

fn client(fx: &Fixture) -> EnvironmentClient {
    EnvironmentClient::new(fx.base.clone(), login())
        .unwrap()
        .with_publish_wait(PublishWait {
            timeout: Duration::from_millis(400),
            interval: Duration::from_millis(20),
        })
}

fn settings() -> EnvironmentSettings {
    EnvironmentSettings {
        name: "probe".into(),
        description: Some("d".into()),
        repositories: vec![Repository {
            repository_id: "github-1615365".into(),
            git_ref: "master".into(),
            mount_path: Some("pprb".into()),
            github_link_id: None,
        }],
        install_script: Some("echo A=one".into()),
        cwd: Some("/workspace".into()),
        network_policy: NetworkPolicy::Restricted {
            presets: vec![],
            egress_rules: vec![EgressRule {
                host: "example.com".into(),
            }],
        },
        share_settings: ShareSettings::Private,
    }
}

#[tokio::test]
async fn create_and_publish_reaches_a_selectable_revision_two() {
    let fx = Fixture::start().await;
    let c = client(&fx);

    let published = c.create_and_publish(&settings()).await.unwrap();

    assert_eq!(published.version_revision, Some(2));
    assert!(published.is_selectable());
    assert_eq!(published.install_script.as_deref(), Some("echo A=one"));
    assert_eq!(published.cwd.as_deref(), Some("/workspace"));
    assert_eq!(published.repositories, settings().repositories);

    let reqs = fx.requests();
    let calls: Vec<(String, String)> =
        reqs.iter().map(|r| (r.method.clone(), r.path.clone())).collect();
    let id = &published.id;
    assert_eq!(
        calls,
        vec![
            ("POST".into(), "/v1/environment-configs".into()),
            (
                "PATCH".into(),
                format!("/v1/environment-configs/{id}/draft")
            ),
            (
                "POST".into(),
                format!("/v1/environment-configs/{id}/draft/approve")
            ),
        ]
    );
    // The draft re-states only the repositories, on the created version.
    let draft_body = reqs[1].body.clone().unwrap();
    assert_eq!(
        draft_body["base_version_id"],
        json!(format!("{id}~cecfgver_1"))
    );
    assert_eq!(
        draft_body.as_object().unwrap().keys().collect::<Vec<_>>(),
        vec!["base_version_id", "repositories"]
    );
    // Approve names the draft's revision.
    assert!(reqs[2].body.clone().unwrap()["expected_revision"].is_u64());
    // Every request carries the login, the account and the product header.
    for r in &reqs {
        assert_eq!(
            r.authorization.as_deref(),
            Some(&*format!("Bearer {TOKEN}"))
        );
        assert_eq!(r.account.as_deref(), Some(ACCOUNT));
        assert_eq!(r.sku.as_deref(), Some("codex"));
    }
}

#[tokio::test]
async fn update_changes_only_what_it_names_and_keeps_the_rest() {
    let fx = Fixture::start().await;
    let c = client(&fx);
    let created = c.create_and_publish(&settings()).await.unwrap();

    let update = EnvironmentUpdate {
        metadata: MetadataChange::default(),
        settings: SettingsChange {
            install_script: Some("echo A=one B=two".into()),
            ..SettingsChange::default()
        },
    };
    let updated = c.update_and_publish(&created.id, &update).await.unwrap();

    assert_eq!(updated.version_revision, Some(3));
    assert_eq!(updated.install_script.as_deref(), Some("echo A=one B=two"));
    // Settings outside the edit keep their values (CODEX-AREQ2).
    assert_eq!(updated.cwd, created.cwd);
    assert_eq!(updated.repositories, created.repositories);
    assert_eq!(updated.network_policy, created.network_policy);
    assert_eq!(updated.name, created.name);

    let draft = fx.requests().into_iter().rfind(|r| r.method == "PATCH").unwrap();
    let body = draft.body.unwrap();
    assert_eq!(
        body.as_object().unwrap().keys().collect::<Vec<_>>(),
        vec!["base_version_id", "install_script"]
    );
}

#[tokio::test]
async fn a_metadata_only_update_publishes_nothing() {
    let fx = Fixture::start().await;
    let c = client(&fx);
    let created = c.create_and_publish(&settings()).await.unwrap();
    let before = fx.requests().len();

    let update = EnvironmentUpdate {
        metadata: MetadataChange {
            name: Some("renamed".into()),
            ..MetadataChange::default()
        },
        settings: SettingsChange::default(),
    };
    let updated = c.update_and_publish(&created.id, &update).await.unwrap();

    assert_eq!(updated.name, "renamed");
    assert_eq!(updated.version_revision, Some(2));
    let after: Vec<_> = fx.requests().into_iter().skip(before).collect();
    let calls: Vec<_> =
        after.iter().map(|r| (r.method.as_str(), r.path.ends_with("/draft"))).collect();
    // A read, then a metadata PATCH on the configuration itself: no draft, no approve.
    assert_eq!(calls, vec![("GET", false), ("PATCH", false)]);
    assert!(after[1].body.clone().unwrap().get("base_version_id").is_none());
}

#[tokio::test]
async fn an_update_refuses_to_publish_someone_elses_pending_draft() {
    let fx = Fixture::start().await;
    let c = client(&fx);
    let created = c.create_and_publish(&settings()).await.unwrap();
    fx.plant_draft(&created.id, "echo someone else");
    let before = fx.requests().len();

    let update = EnvironmentUpdate {
        metadata: MetadataChange::default(),
        settings: SettingsChange {
            cwd: Some("/workspace/pprb".into()),
            ..SettingsChange::default()
        },
    };
    let err = c.update_and_publish(&created.id, &update).await.unwrap_err();

    assert_eq!(err.code(), "pending_draft");
    // Only the read: nothing was written.
    let after: Vec<_> = fx.requests().into_iter().skip(before).collect();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].method, "GET");
    // The published version is unchanged.
    assert_eq!(c.get(&created.id).await.unwrap().version_revision, Some(2));
}

#[tokio::test]
async fn a_failed_approve_after_create_names_the_created_id() {
    let fx = Fixture::start().await;
    fx.set_faults(Faults {
        approve_status: Some(503),
        ..Faults::default()
    });
    let c = client(&fx);

    let err = c.create_and_publish(&settings()).await.unwrap_err();

    let CodexCloudError::CreatedNotPublished { id, source } = &err else {
        panic!("expected created_not_published, got {err:?}");
    };
    assert!(id.contains("asenvcfg_"));
    assert_eq!(source.code(), "api_error");
    assert!(err.to_string().contains(id.as_str()));
}

#[tokio::test]
async fn a_stale_base_version_is_a_conflict_not_retried() {
    let fx = Fixture::start().await;
    let c = client(&fx);
    let created = c.create_and_publish(&settings()).await.unwrap();
    let before = fx.requests().len();

    let err = c
        .edit_draft(
            &created.id,
            "stale-version",
            &SettingsChange {
                cwd: Some("/x".into()),
                ..SettingsChange::default()
            },
        )
        .await
        .unwrap_err();

    assert_eq!(err.code(), "conflict");
    assert_eq!(fx.requests().len(), before + 1);
}

#[tokio::test]
async fn the_publication_wait_follows_a_pending_version_to_ready_or_failed() {
    let fx = Fixture::start().await;
    fx.set_faults(Faults {
        pending_reads: 2,
        ..Faults::default()
    });
    let c = client(&fx);
    let ok = c.create_and_publish(&settings()).await.unwrap();
    assert!(ok.is_selectable());

    fx.set_faults(Faults {
        pending_reads: 2,
        fail_publication: true,
        ..Faults::default()
    });
    let err = c
        .update_and_publish(
            &ok.id,
            &EnvironmentUpdate {
                metadata: MetadataChange::default(),
                settings: SettingsChange {
                    cwd: Some("/y".into()),
                    ..SettingsChange::default()
                },
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "publish_failed");
}

#[tokio::test]
async fn a_publication_still_pending_after_the_wait_times_out() {
    let fx = Fixture::start().await;
    fx.set_faults(Faults {
        pending_reads: 10_000,
        ..Faults::default()
    });
    let err = client(&fx).create_and_publish(&settings()).await.unwrap_err();
    let CodexCloudError::CreatedNotPublished { source, .. } = err else {
        panic!("expected created_not_published");
    };
    assert_eq!(source.code(), "publish_timeout");
}

#[tokio::test]
async fn list_follows_pages_and_scopes() {
    let fx = Fixture::start().await;
    let c = client(&fx);
    let mut shared = settings();
    shared.share_settings = ShareSettings::Workspace;
    let a = c.create_and_publish(&settings()).await.unwrap();
    let b = c.create_and_publish(&settings()).await.unwrap();
    let w = c.create_and_publish(&shared).await.unwrap();

    let user: Vec<String> =
        c.list(ListScope::User).await.unwrap().into_iter().map(|e| e.id).collect();
    let workspace: Vec<String> =
        c.list(ListScope::Workspace).await.unwrap().into_iter().map(|e| e.id).collect();

    assert_eq!(user, vec![a.id, b.id]);
    assert_eq!(workspace, vec![w.id]);
}

#[tokio::test]
async fn a_401_is_an_expired_login_and_no_error_carries_the_token() {
    let fx = Fixture::start().await;
    fx.set_faults(Faults {
        unauthorized: true,
        ..Faults::default()
    });
    let err = client(&fx).get("u1~asenvcfg_1").await.unwrap_err();

    assert_eq!(err.code(), "login_expired");
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains(TOKEN), "the token leaked: {shown}");
    assert!(shown.contains("[redacted]"));
}

#[tokio::test]
async fn an_unknown_id_is_not_found() {
    let fx = Fixture::start().await;
    let err = client(&fx).get("missing~asenvcfg_0").await.unwrap_err();
    assert_eq!(
        err,
        CodexCloudError::NotFound {
            id: "missing~asenvcfg_0".into()
        }
    );
}

#[test]
fn the_base_url_override_must_not_send_the_token_elsewhere() {
    let env = |u: &str| CodexEnv {
        codex_home: None,
        home: None,
        base_url: Some(u.into()),
    };
    assert!(
        resolve_base_url(&CodexEnv::default())
            .unwrap()
            .as_str()
            .starts_with("https://codex-cloud-backend.chatgpt.com")
    );
    assert!(resolve_base_url(&env("http://127.0.0.1:9")).is_ok());
    assert!(resolve_base_url(&env("http://localhost:9")).is_ok());
    assert!(resolve_base_url(&env("https://example.test")).is_ok());
    for bad in [
        "http://example.test",
        "ftp://127.0.0.1",
        "https://u:p@example.test",
        "nonsense",
    ] {
        assert_eq!(
            resolve_base_url(&env(bad)).unwrap_err().code(),
            "invalid_base_url",
            "{bad}"
        );
    }
}

#[tokio::test]
async fn delete_removes_the_configuration() {
    let fx = Fixture::start().await;
    let c = client(&fx);
    let created = c.create_and_publish(&settings()).await.unwrap();
    c.delete(&created.id).await.unwrap();
    assert_eq!(c.get(&created.id).await.unwrap_err().code(), "not_found");
    assert_eq!(c.delete(&created.id).await.unwrap_err().code(), "not_found");
}
