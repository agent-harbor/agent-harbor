// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client against the real Codex Cloud (milestone CODEX-M1, the API half
//! of `codex_cloud_creates_and_uses_a_published_environment` and
//! `codex_cloud_republishes_changes_to_an_existing_environment`).
//!
//! Ignored by default; run it with `--run-ignored only` and
//! `AH_TEST_REQUIRE_REAL_CODEX_CLOUD=1`. It then fails rather than skips when
//! the login is missing. It uses the Codex login of
//! `$CODEX_HOME` (or `~/.codex`), creates one private configuration, checks
//! that it is selectable and listed, edits one setting and checks that the
//! others kept their values, and deletes the configuration. Observing the
//! settings inside a Codex Cloud thread is the session half: `codex exec
//! --cloud --env <id>` on a host holding the login (milestone notes).

use ah_codex_cloud::client::resolve_base_url;
use ah_codex_cloud::login::now_unix;
use ah_codex_cloud::{
    CodexEnv, CodexLogin, EgressRule, EnvironmentClient, EnvironmentSettings, EnvironmentUpdate,
    ListScope, MetadataChange, NetworkPolicy, SettingsChange, ShareSettings,
};

const GATE: &str = "AH_TEST_REQUIRE_REAL_CODEX_CLOUD";

#[tokio::test]
#[ignore = "real Codex Cloud: run with --run-ignored only and AH_TEST_REQUIRE_REAL_CODEX_CLOUD=1"]
async fn create_publish_edit_republish_and_delete_on_codex_cloud() {
    assert_eq!(
        std::env::var(GATE).as_deref(),
        Ok("1"),
        "{GATE}=1 is required: this test writes to a real Codex Cloud account"
    );
    let env = CodexEnv::from_process();
    let path = env.auth_file(None).expect("a Codex home");
    let login = CodexLogin::read(&path, now_unix()).expect("a usable Codex login");
    let client = EnvironmentClient::new(resolve_base_url(&env).unwrap(), login).unwrap();

    let name = format!("ah-codex-live-{}", now_unix());
    let created = client
        .create_and_publish(&EnvironmentSettings {
            name: name.clone(),
            description: Some("Agent Harbor live test; deleted at its end".into()),
            repositories: vec![],
            install_script: Some("echo AH_LIVE=one".into()),
            cwd: Some("/workspace".into()),
            network_policy: NetworkPolicy::Disabled,
            share_settings: ShareSettings::Private,
        })
        .await
        .expect("create and publish");
    let id = created.id.clone();

    // Whatever the checks find, the configuration is deleted before the test
    // reports them.
    let checked = checks(&client, &created, &name).await;
    client.delete(&id).await.expect("delete");
    let gone = client.get(&id).await;
    assert!(
        matches!(gone, Err(ref e) if e.code() == "not_found"),
        "{id} still readable after delete: {gone:?}"
    );
    checked.unwrap();
}

/// Fails with a message instead of panicking, so the caller can clean up.
macro_rules! ensure {
    ($cond:expr, $($msg:tt)+) => {
        if !$cond {
            return Err(format!($($msg)+));
        }
    };
}

async fn checks(
    client: &EnvironmentClient,
    created: &ah_codex_cloud::EnvironmentConfig,
    name: &str,
) -> Result<(), String> {
    let id = &created.id;
    ensure!(
        created.is_selectable(),
        "created is not selectable: {created:?}"
    );
    let listed = client.list(ListScope::User).await.map_err(|e| e.to_string())?;
    ensure!(listed.iter().any(|e| &e.id == id), "{id} not listed");

    let updated = client
        .update_and_publish(
            id,
            &EnvironmentUpdate {
                metadata: MetadataChange::default(),
                settings: SettingsChange {
                    network_policy: Some(NetworkPolicy::Restricted {
                        presets: vec![],
                        egress_rules: vec![EgressRule {
                            host: "example.com".into(),
                        }],
                    }),
                    ..SettingsChange::default()
                },
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    ensure!(
        updated.is_selectable(),
        "updated is not selectable: {updated:?}"
    );
    ensure!(
        updated.version_revision > created.version_revision,
        "revision did not advance: {:?} -> {:?}",
        created.version_revision,
        updated.version_revision
    );
    ensure!(
        matches!(
            updated.network_policy,
            Some(NetworkPolicy::Restricted { .. })
        ),
        "network policy not changed: {:?}",
        updated.network_policy
    );
    // Settings outside the edit keep their values (CODEX-AREQ2).
    let read = client.get(id).await.map_err(|e| e.to_string())?;
    ensure!(
        read.cwd.as_deref() == Some("/workspace"),
        "cwd changed: {:?}",
        read.cwd
    );
    ensure!(
        read.install_script.as_deref() == Some("echo AH_LIVE=one"),
        "install script changed: {:?}",
        read.install_script
    );
    ensure!(read.name == name, "name changed: {}", read.name);
    Ok(())
}
