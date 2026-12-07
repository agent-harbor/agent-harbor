// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CKS-M1 (`specs/Configuration.md` § "Key scopes: daemon-wide and
//! task-scoped keys", "Default scope and migration"): the daemon's readers of
//! its own settings read the host's configuration, never the configuration of
//! the directory the daemon happens to run in.
//!
//! No stand-ins: each reader is the production function, over the real
//! `config-core` loader, with the per-user locations in a private directory
//! ([`TestUserProfile`]) and the process's working directory in a real
//! workspace (a `.ah-workspace` marker and an uncommitted
//! `.agents/workspace.toml`, which workspace detection loads as the root
//! source's file).

use crate::test_env::{EnvSnapshot, TestUserProfile};

/// A workspace whose root source's file is `workspace_file`.
fn workspace_with(workspace_file: &str) -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix("cks-m1-workspace-")
        .tempdir()
        .expect("create the workspace");
    std::fs::write(dir.path().join(ah_core::workspace::WORKSPACE_MARKER), "")
        .expect("write the workspace marker");
    let agents = dir.path().join(".agents");
    std::fs::create_dir_all(&agents).expect("create .agents");
    std::fs::write(agents.join("workspace.toml"), workspace_file)
        .expect("write the workspace file");
    dir
}

/// Each moved daemon reader, run with its working directory in a workspace
/// whose file sets the reader's keys, sees the host value: the autostart
/// self-heal (`daemon.autostart`), fleet reconciliation
/// (`daemon.accept-remote-tasks`), the account limits scheduler
/// (`credentials.account-limits.refresh-enabled`), its hub relay
/// (`credentials.account-limits.hub-timeout`) and its importer (the
/// `[credentials]` registry configuration, `credentials.crypto`).
#[test]
#[serial_test::serial(env)]
fn daemon_readers_never_resolve_the_working_directory() {
    let _env = EnvSnapshot::take();
    let profile = TestUserProfile::enter();
    let workspace = workspace_with(
        "[daemon]\nautostart = true\naccept-remote-tasks = false\n\n\
         [credentials.account-limits]\nrefresh-enabled = true\nhub-timeout = \"9s\"\n\n\
         [credentials.crypto]\ncache-ttl-secs = 61\n",
    );

    // The host's answers, from a directory in no workspace.
    std::env::set_current_dir(profile.path()).expect("leave every workspace");
    let host = crate::config::load_host_config().expect("load the host configuration");
    let host_settings =
        ah_rest_server::account_limits::settings::settings_from_resolved_json(&host.resolved_json)
            .expect("the host's account limits settings");
    let host_credentials = ah_credentials::CredentialsConfig::from_resolved_config(
        &host.resolved_json,
        &host.provenance,
        crate::config::base_config_dir(&host.paths),
    )
    .expect("the host's credentials configuration");

    std::env::set_current_dir(workspace.path()).expect("enter the workspace");
    // Vacuity guard: workspace detection from here loads the file.
    let detected = crate::config::WorkspaceResolution::detect(workspace.path())
        .expect("the workspace is detected");
    assert!(
        detected
            .source
            .layer()
            .is_some_and(|layer| layer.contents.contains("autostart")),
        "the workspace file is the selected source's"
    );

    let daemon = super::runtime::daemon_configuration().expect("the daemon's configuration");
    assert_eq!(
        super::runtime::run_at_startup_configured(&daemon.resolved_json),
        super::runtime::run_at_startup_configured(&host.resolved_json),
        "autostart self-heal"
    );
    assert!(
        !super::runtime::run_at_startup_configured(&daemon.resolved_json),
        "the host leaves daemon.autostart unset"
    );
    assert!(
        crate::fleet::accept_remote_tasks_from_config(&daemon),
        "fleet reconciliation: daemon.accept-remote-tasks is the host's (unset: true)"
    );

    let scheduler =
        super::account_limits_scheduler::configured_settings().expect("the scheduler's settings");
    assert_eq!(
        scheduler.refresh_enabled, host_settings.refresh_enabled,
        "account limits scheduler"
    );
    assert!(!scheduler.refresh_enabled);

    let (_, relay) = super::account_limits_sync::hub_reader_inputs();
    assert_eq!(
        relay.hub_timeout, host_settings.hub_timeout,
        "account limits hub relay"
    );
    assert_ne!(relay.hub_timeout, std::time::Duration::from_secs(9));

    let importer = super::account_limits_import::daemon_credentials_config()
        .expect("the importer's credentials configuration");
    assert_eq!(
        importer.crypto.cache_ttl_secs, host_credentials.crypto.cache_ttl_secs,
        "account limits importer"
    );
    assert_ne!(importer.crypto.cache_ttl_secs, 61);
}
