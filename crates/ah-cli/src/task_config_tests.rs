// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CKS-M2 verification 2: the daemon and the `ah agent start` it launches
//! resolve one task's configuration from the same layers
//! (`specs/Configuration.md` § "Key scopes" → "Per-task resolution").
//!
//! The daemon's half is the executor's: `gather_task_config_inputs` over a
//! real SQLite database (an organization fragment with a pin, the workspace's
//! catalog enrollment), `resolve_task_configuration` over the inputs, and the
//! file the executor names to the launch (`write_task_config_file`). The
//! launcher's half is the configuration loading every session resolution of
//! `ah agent start` goes through (`load_config` with the launch's `--cwd`),
//! run in this process with the launch's environment variable set and with
//! the working directory elsewhere. That is the one stand-in: the launch's
//! process boundary. A spawned `ah` would have to print its resolution for
//! the test to read, and no command of `ah agent start` prints one.
//!
//! The per-user locations are a private directory ([`TestUserProfile`]); the
//! workspace is a real Git repository with an `.ah-workspace` marker and a
//! committed workspace file at the enrolled revision.

use crate::test_env::{EnvSnapshot, TestUserProfile};
use ah_process_output::ReliableOutput;
use ah_rest_server::task_config::{
    TASK_CONFIG_ENV, gather_task_config_inputs, resolve_task_configuration, write_task_config_file,
};

/// Run `git` in `dir`, failing the test when it fails.
fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=cks",
            "-c",
            "user.email=cks@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The layers of a resolution as (scope tag, tier, origin), lowest first,
/// without the built-in Extensions' default enablement: a layer the launcher
/// adds for its Extension resolution over the task's resolution.
fn layers(views: &[ah_config_types::sandbox_profiles::ConfigLayerView]) -> Vec<String> {
    let builtin = config_core::Scope::BuiltIn.policy_tag();
    views
        .iter()
        .filter(|view| view.scope.tag != builtin)
        .map(|view| {
            format!(
                "{} ({:?}) {}",
                view.scope.tag,
                view.scope.tier,
                view.origin.as_deref().unwrap_or("-")
            )
        })
        .collect()
}

/// The winning scope of each key, without the keys the built-in layer won
/// and without the keys the environment won: the environment layer is each
/// resolving process's own (Configuration.md open question 6), and the
/// launched process's carries the launch's control-plane variables
/// (`AH_TASK_CONFIG` among them) that the daemon's does not.
fn winners(
    provenance: &config_core::provenance::Provenance,
) -> std::collections::BTreeMap<String, String> {
    provenance
        .winner
        .iter()
        .filter(|(_, scope)| {
            !matches!(
                **scope,
                config_core::Scope::BuiltIn | config_core::Scope::Env
            )
        })
        .map(|(key, scope)| (key.clone(), scope.policy_tag().to_string()))
        .collect()
}

/// For one task, the layers, tiers and winners of the daemon's resolution
/// and of the launched process's are the same, and include the enrolled
/// workspace file, the repository's file at the root discovered from the
/// workspace root and the organization's database layer with its pin.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(env)]
async fn the_daemon_and_the_launched_process_resolve_the_same_layers() {
    use ah_local_db::{
        AcceptedSource, ConfigFragmentsStore, Database, Enrollment, EnrollmentState, FragmentScope,
        NewConfigFragment, SourceKind, WorkspaceCatalog,
    };
    let _env = EnvSnapshot::take();
    let profile = TestUserProfile::enter();
    let ah_home = std::path::PathBuf::from(std::env::var_os("AH_HOME").expect("AH_HOME"));
    std::fs::write(
        ah_home.join("config.toml"),
        "[repository-fetcher]\ninterval = \"7m\"\n",
    )
    .expect("user file");

    // The workspace: enrolled, its committed workspace file at the enrolled
    // revision, a repository file, and a subdirectory the launch runs in.
    let root = profile.path().join("workspace");
    std::fs::create_dir_all(root.join(".agents")).expect("mkdir");
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    git(&root, &["init", "-q"]);
    let uid = ah_core::workspace::WorkspaceUid::generate();
    ah_core::workspace::write_workspace_config(
        &root,
        &ah_core::workspace::WorkspaceConfig {
            id: Some(uid.clone()),
            ..Default::default()
        },
    )
    .expect("marker");
    std::fs::write(
        root.join(".agents/workspace.toml"),
        "[inbox]\ndefault-priority = \"high\"\n[repository-fetcher]\ninterval = \"1m\"\n",
    )
    .expect("workspace file");
    std::fs::write(
        root.join(".agents/config.toml"),
        "[extensions.delta.options]\ngreeting = \"repo\"\n",
    )
    .expect("repository file");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "workspace"]);
    let head = git(&root, &["rev-parse", "HEAD"]);

    // The daemon's database: the organization's fragment (with a pin) and
    // the workspace's enrollment.
    let db_dir = profile.path().join("daemon-db");
    std::fs::create_dir_all(&db_dir).expect("mkdir");
    let db = Database::open_sqlite_path(&db_dir.join("daemon.sqlite"), &Default::default())
        .await
        .expect("database");
    let org = ah_local_db::DEFAULT_TENANT_ID;
    ConfigFragmentsStore::for_database(&db)
        .upsert_fragment(
            org,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "cks".to_string(),
                document: serde_json::json!({"extensions": {"delta": {"options": {"tone": "org"}}}}),
                enforced: vec!["extensions.delta.options.tone".to_string()],
                updated_by: None,
            },
        )
        .await
        .expect("organization fragment");
    {
        let mut tx = db.begin_tenant_tx(org).await.expect("tenant transaction");
        let source = AcceptedSource {
            kind: SourceKind::Root,
            repository: Some(".".to_string()),
            path: Some(".agents/workspace.toml".to_string()),
            revision: Some(head),
            materializer: None,
        };
        WorkspaceCatalog::enroll(
            tx.as_mut(),
            org,
            None,
            uid.as_str(),
            Enrollment {
                name: "workspace",
                source: &source,
                principal: "local:cks",
                state: EnrollmentState::Enrolled,
            },
        )
        .await
        .expect("enroll");
        tx.commit().await.expect("commit");
    }

    // The daemon's half, in a directory that is no workspace.
    let elsewhere = profile.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir");
    std::env::set_current_dir(&elsewhere).expect("cd");
    let scope = ah_local_db::SessionConfigScope {
        org_id: org.to_string(),
        team_id: None,
        workspace_uid: None,
        repo_key: None,
    };
    let inputs = gather_task_config_inputs(&db, &scope, Some(&root))
        .await
        .expect("gather the task's inputs");
    let daemon = resolve_task_configuration(&inputs, None, None, &[])
        .expect("the daemon's resolution")
        .resolved;
    let named = write_task_config_file(&profile.path().join("launch"), &inputs).expect("write");

    // The launched process's half: `ah agent start --cwd <workspace>/src`,
    // named the inputs, with its working directory elsewhere.
    std::env::set_var(TASK_CONFIG_ENV, &named);
    let launched = tokio::task::spawn_blocking({
        let cwd = root.join("src").to_string_lossy().into_owned();
        move || crate::config::load_config(Some(&cwd), None, None)
    })
    .await
    .expect("join")
    .expect("the launched process's resolution");

    let daemon_layers = layers(&daemon.layer_views());
    assert_eq!(
        layers(launched.effective.layers()),
        daemon_layers,
        "the same layers and tiers"
    );
    assert_eq!(
        winners(&launched.provenance),
        winners(&daemon.provenance),
        "the same winners"
    );
    for expected in [
        "workspace-file (Configured)",
        "db-org (",
        "repo (Untrusted)",
        "user (",
    ] {
        assert!(
            daemon_layers.iter().any(|layer| layer.starts_with(expected)),
            "{expected} is among the layers: {daemon_layers:#?}"
        );
    }
    let value = |json: &serde_json::Value, key: &str| {
        key.split('.').fold(json.clone(), |node, part| node[part].clone())
    };
    for json in [&daemon.json, &launched.resolved_json] {
        assert_eq!(
            value(json, "inbox.default-priority"),
            serde_json::json!("high")
        );
        assert_eq!(
            value(json, "extensions.delta.options.greeting"),
            serde_json::json!("repo")
        );
        assert_eq!(
            value(json, "extensions.delta.options.tone"),
            serde_json::json!("org")
        );
        assert_eq!(
            value(json, "repository-fetcher.interval"),
            serde_json::json!("7m")
        );
    }
}
